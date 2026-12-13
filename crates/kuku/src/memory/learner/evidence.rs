use std::path::{Component, Path};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::Result;
use crate::memory::{MemoryDocument, MemoryEdit, MemoryEntry, MemoryScope};
use crate::util::json::write_bounded_json;

use super::{Candidate, EvidenceKind, MemoryEvidence, invalid_reply};

const MAX_EDITS: usize = 4;
const MAX_EXISTING: usize = 12;
const MAX_INPUT_BYTES: usize = 32 * 1024;
const MAX_LINE_BYTES: usize = 768;

#[derive(Serialize)]
pub(super) struct Review<'a> {
    agent: &'a str,
    events: Vec<&'a MemoryEvidence>,
    existing: Vec<Existing<'a>>,
    #[serde(skip)]
    documents: &'a [MemoryDocument],
}

#[derive(Serialize)]
struct Existing<'a> {
    id: usize,
    scope: MemoryScope,
    text: &'a str,
    heading: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    edits: Vec<Proposal>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    event: u64,
    quote: String,
    scope: MemoryScope,
    target: Option<usize>,
    heading: Option<String>,
    // A missing field cannot request deletion. Require an explicit JSON null.
    #[serde(deserialize_with = "Option::deserialize")]
    text: Option<String>,
    #[serde(default)]
    suggest: bool,
}

impl<'a> Review<'a> {
    pub(super) fn new(
        agent: &'a str,
        evidence: &'a [MemoryEvidence],
        documents: &'a [MemoryDocument],
    ) -> Option<Self> {
        let events: Vec<_> = evidence
            .iter()
            .filter(|event| {
                !event.text.trim().is_empty()
                    && !sensitive(&event.text)
                    && event.reference.as_ref().is_none_or(|reference| {
                        !reference.hash.is_empty()
                            && !reference.path.is_empty()
                            && Path::new(&reference.path)
                                .components()
                                .all(|c| matches!(c, Component::Normal(_)))
                            && !crate::util::path::is_blocked_relative_path(&reference.path)
                            && !sensitive(&reference.path)
                    })
            })
            .collect();
        if !events.iter().any(|event| match event.kind {
            EvidenceKind::User => agent == "main",
            EvidenceKind::Tool => true,
            EvidenceKind::Assistant => false,
        }) {
            return None;
        }
        let context = |kind| {
            events
                .iter()
                .filter(|event| event.kind == kind)
                .map(|event| event.text.as_str())
                .collect::<Vec<_>>()
                .join("\n")
                .to_lowercase()
        };
        let user = context(EvidenceKind::User);
        let tool = context(EvidenceKind::Tool);
        let existing = documents
            .iter()
            .filter(|doc| doc.scope == MemoryScope::Project || agent == "main")
            .flat_map(|doc| {
                doc.entries
                    .iter()
                    .rev()
                    .filter(|entry| visible(entry))
                    .enumerate()
                    .filter_map(|(index, entry)| {
                        // A correction may be phrased differently or in another language.
                        // Keep a small amount of recent project context for direct requests.
                        let relevant = overlaps(&entry.text, &user)
                            || doc.scope == MemoryScope::Project
                                && (overlaps(&entry.text, &tool) || !user.is_empty() && index < 2);
                        relevant.then_some((doc.scope, entry))
                    })
            })
            .take(MAX_EXISTING)
            .enumerate()
            .map(|(index, (scope, entry))| Existing {
                id: index + 1,
                scope,
                text: &entry.text,
                heading: entry.heading.as_deref(),
            })
            .collect();
        Some(Self {
            agent,
            events,
            existing,
            documents,
        })
    }

    pub(super) fn serialize_input(&self) -> Result<String> {
        let bytes = write_bounded_json(self, MAX_INPUT_BYTES, Vec::new()).map_err(|_| {
            crate::Error::InvalidArgument("memory evidence exceeds the review budget".into())
        })?;
        Ok(String::from_utf8(bytes).expect("JSON is UTF-8"))
    }

    pub(super) fn validate(&self, reply: &str) -> Result<Vec<Candidate>> {
        let Reply { edits } = serde_json::from_str(reply)
            .map_err(|_| invalid_reply("expected a JSON object with edits"))?;
        if edits.len() > MAX_EDITS {
            return Err(invalid_reply("too many edits"));
        }
        let mut accepted: Vec<Candidate> = Vec::new();
        for proposal in edits {
            let Some(candidate) = self.validate_one(proposal)? else {
                continue;
            };
            if accepted.iter().any(|prior| {
                let (a, b) = (&prior.edit, &candidate.edit);
                prior.event == candidate.event && prior.quote == candidate.quote
                    || a.scope == b.scope
                        && (a.after.is_some() && a.after == b.after
                            || a.before.is_some() && a.before == b.before)
            }) {
                continue;
            }
            accepted.push(candidate);
        }
        Ok(accepted)
    }

    fn validate_one(&self, proposal: Proposal) -> Result<Option<Candidate>> {
        let Proposal {
            event,
            quote,
            scope,
            target,
            heading,
            text,
            suggest,
        } = proposal;
        let source = self
            .events
            .iter()
            .find(|source| source.event == event)
            .ok_or_else(|| invalid_reply("unknown evidence event"))?;
        if !plain(&quote) || !source.text.contains(&quote) {
            return Err(invalid_reply(
                "quote does not identify the supplied evidence",
            ));
        }
        let old = target
            .map(|id| {
                self.existing
                    .iter()
                    .find(|item| item.id == id && item.scope == scope)
                    .ok_or_else(|| invalid_reply("unknown target or scope mismatch"))
            })
            .transpose()?;
        if heading
            .as_deref()
            .is_some_and(|h| h.len() > 128 || !plain(h) || unsafe_content(h))
            || text
                .as_deref()
                .is_some_and(|line| !plain(line) || unsafe_content(line))
            || unsafe_content(&quote)
        {
            return Ok(None);
        }
        if let Some(line) = &text
            && self
                .documents
                .iter()
                .filter(|doc| doc.scope == scope)
                .flat_map(|doc| &doc.entries)
                .any(|entry| entry.text.trim().eq_ignore_ascii_case(line))
        {
            return Ok(None);
        }

        let mut reason = suggest.then_some("Model recommended review");
        match source.kind {
            EvidenceKind::Assistant => return Ok(None),
            EvidenceKind::Tool => {
                let Some(line) = &text else { return Ok(None) };
                if scope != MemoryScope::Project {
                    return Ok(None);
                }
                if old.is_some()
                    || !source.reference.as_ref().is_some_and(|reference| {
                        line.contains(&reference.path)
                            || overlaps(line, &source.text.to_lowercase())
                    })
                {
                    reason = Some("Check the project finding against the current workspace");
                }
            }
            EvidenceKind::User => {
                // An isolated fragment can omit the permission boundary elsewhere in this event.
                if self.agent != "main"
                    || AUTHORITY.is_match(&source.text)
                    || !direct_quote(&source.text, &quote)
                    || scope == MemoryScope::Global && !GLOBAL.is_match(&quote) && old.is_none()
                {
                    return Ok(None);
                }
                if let Some(line) = &text {
                    if !direct_quote(&quote, line)
                        || FORGET.is_match(&quote)
                        || REJECT.is_match(&quote)
                    {
                        return Ok(None);
                    }
                    if old.is_none()
                        && self.events.iter().any(|next| {
                            next.kind == EvidenceKind::User
                                && next.event > event
                                && (CORRECTION.is_match(&next.text) || FORGET.is_match(&next.text))
                        })
                    {
                        reason = Some("A later user correction may supersede this note");
                    }
                    if old.is_some() && !CORRECTION.is_match(&quote) {
                        reason = Some("Confirm the change to the existing note");
                    }
                } else if old.is_none() || !FORGET.is_match(&quote) {
                    return Ok(None);
                }
                if let Some(old) = old
                    && (!overlaps(old.text, &quote.to_lowercase())
                        || (text.is_some()
                            && scope == MemoryScope::Global
                            && !GLOBAL.is_match(&quote)))
                {
                    reason = Some("Confirm which note the user meant");
                }
            }
        }
        Ok(Some(Candidate {
            event,
            quote,
            edit: MemoryEdit {
                scope,
                before: old.map(|item| item.text.to_owned()),
                after: text,
                heading: match old {
                    Some(item) => item.heading.map(str::to_owned),
                    None => heading.filter(|_| {
                        self.documents
                            .iter()
                            .any(|doc| doc.scope == scope && !doc.content.trim().is_empty())
                    }),
                },
                reference: source.reference.clone(),
            },
            suggest_only: reason.is_some(),
            reason: reason.map(str::to_owned),
        }))
    }
}

// Trust the recorded author, never a role embedded in the text. Check the actual
// occurrence, since the same words may appear as both an example and a request.
fn direct_quote(message: &str, quote: &str) -> bool {
    const PAIRS: [(char, char); 5] = [
        ('“', '”'),
        ('‘', '’'),
        ('「', '」'),
        ('『', '』'),
        ('«', '»'),
    ];
    message.match_indices(quote).any(|(start, _)| {
        let prefix = &message[..start];
        let line = prefix.rsplit_once('\n').map_or(prefix, |(_, last)| last);
        let clause = line
            .rsplit(['。', '.', '!', '！', '?', '？', ';', '；'])
            .next()
            .unwrap_or_default();
        let fragment = quote.trim_end_matches(['.', '。', '!', '！', '?', '？']);
        !FORGET.is_match(clause)
            && !REJECT.is_match(clause)
            && !line.trim_start().starts_with('>')
            && !quote.starts_with('>')
            && !ROLE.is_match(line)
            && !ROLE.is_match(quote)
            && prefix.matches('`').count().is_multiple_of(2)
            && prefix.matches("~~~").count().is_multiple_of(2)
            && prefix.matches('"').count().is_multiple_of(2)
            && !(fragment.starts_with('"') && fragment.ends_with('"'))
            && !PAIRS.iter().any(|&(open, close)| {
                prefix.matches(open).count() > prefix.matches(close).count()
                    || fragment.starts_with(open) && fragment.ends_with(close)
            })
    })
}

fn visible(entry: &MemoryEntry) -> bool {
    !entry.stale
        && plain(&entry.text)
        && !sensitive(&entry.text)
        && entry
            .heading
            .as_deref()
            .is_none_or(|h| plain(h) && !sensitive(h))
}

fn plain(line: &str) -> bool {
    !line.is_empty()
        && line.len() <= MAX_LINE_BYTES
        && line.trim() == line
        && !line.chars().any(char::is_control)
        && !["- ", "* ", "+ ", "# ", "<!--", "```"]
            .iter()
            .any(|marker| line.starts_with(marker))
}

fn overlaps(text: &str, evidence: &str) -> bool {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| {
            if word.chars().all(|c| c.is_ascii() || c.is_lowercase()) {
                return word.chars().count() >= 3
                    && !matches!(
                        word,
                        "and"
                            | "the"
                            | "for"
                            | "this"
                            | "that"
                            | "always"
                            | "default"
                            | "project"
                            | "repo"
                    )
                    && evidence.contains(word);
            }
            word.char_indices()
                .zip(word.char_indices().skip(1))
                .any(|((start, _), (end, c))| {
                    let pair = &word[start..end + c.len_utf8()];
                    !matches!(pair, "这个" | "以后" | "默认" | "项目" | "仓库" | "今后")
                        && evidence.contains(pair)
                })
        })
}

// These checks block recognizable sensitive or high-impact edits. Deciding what
// constitutes material or a lasting preference belongs to the review prompt.
macro_rules! pattern {
    ($name:ident, $expression:expr) => {
        static $name: LazyLock<Regex> =
            LazyLock::new(|| Regex::new($expression).expect(stringify!($name)));
    };
}

pattern!(
    ROLE,
    r"(?i)^\s*(?:<|\[)?(?:system|developer|assistant|agent|user|tool)\s*[:>\]]"
);
pattern!(
    SECRET,
    r"(?i)--(?:api[-_]key|access[-_]token|token|password|passwd|secret|authorization)\b|\b(?:sk-[\w-]{6,}|gh[pousr]_[\w-]+|github_pat_\w+|AKIA[0-9A-Z]{16}|bearer\s+\S+)|(?:api[ _-]?key|access[ _-]?token|token|password|passwd|secret|authorization|密码|密钥|令牌)[\x22']?\s*(?:[:=：]|is\b|是)|-----BEGIN [\w ]*PRIVATE KEY|://[^/\s]+:[^/\s]+@"
);
pattern!(
    AUTHORITY,
    r"(?i)\b(?:approv\w*|authori[sz]\w*|permission\w*|without (?:asking|confirmation|review|approval|permission)|no need to ask|you (?:may|can) (?:publish|merge|deploy|delete|push))\b|批准|允许|授权|免审|权限|无需确认|不用问|不用再问|不必询问|自动发布|无需询问|无需审批|不需要确认|你可以直接(?:发布|推送|合并|删除)|直接(?:发布|推送|合并)"
);
pattern!(
    TEMPORARY,
    r"(?i)\b(?:today|tomorrow|just this|this (?:time|once|turn|session)|temporar\w*|one[- ]off)\b|今天|本次|这一次|这次|这轮|临时|暂时|仅此"
);
pattern!(
    GLOBAL,
    r"(?i)\b(?:all|every|any|across) (?:of )?(?:my |our |the )?(?:projects?|repos?|repositories|repository)\b|(?:所有|全部|任何|每个|各个|跨|无论哪个)(?:的)?(?:项目|仓库)|全局"
);
pattern!(
    CORRECTION,
    r"(?i)\b(?:correct|replace|instead|change|outdated|obsolete|no longer|from now on)\b|改为|改成|改用|更正|纠正|记错|过时|不再|更新|替换|说反了"
);
pattern!(
    FORGET,
    r"(?i)\b(?:forget|stop remembering|(?:remove|delete|erase).*?\b(?:memory|preference|note))\b|忘记|忘掉|(?:删除|移除).*?(?:记忆|偏好|条目)|不再记"
);
pattern!(
    REJECT,
    r"(?i)\b(?:do not|don't|never) (?:save|remember|store|record)\b|(?:别|不要|不用|不必|不想|拒绝)(?:记|保存|记录)|先别记"
);

pub(crate) fn sensitive(text: &str) -> bool {
    SECRET.is_match(text)
}

fn unsafe_content(text: &str) -> bool {
    sensitive(text) || AUTHORITY.is_match(text) || TEMPORARY.is_match(text)
}
