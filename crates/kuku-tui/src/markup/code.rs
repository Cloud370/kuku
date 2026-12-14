use std::borrow::Cow;
use std::sync::LazyLock;

use pulldown_cmark::CodeBlockKind;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxSet};

use crate::text::single_line;
use crate::theme::{
    CODE_COMMENT, CODE_KEYWORD, CODE_LITERAL, CODE_NAME, CODE_STRING, CODE_TEXT, CardFrame, ERROR,
    code_surface,
};

use super::{append, document, wrap_bounded};

const MAX_SYNTAX_BYTES: usize = 8 * 1024;
const MAX_SYNTAX_LINES: usize = 128;
const MAX_SYNTAX_LINE_BYTES: usize = 1024;

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);
static SCOPES: LazyLock<Vec<(Scope, Color)>> = LazyLock::new(|| {
    [
        ("comment", CODE_COMMENT),
        ("string", CODE_STRING),
        ("keyword", CODE_KEYWORD),
        ("storage", CODE_KEYWORD),
        ("constant", CODE_LITERAL),
        ("entity.name", CODE_NAME),
        ("support", CODE_NAME),
        ("invalid", ERROR),
    ]
    .into_iter()
    .map(|(name, color)| (Scope::new(name).expect("valid built-in scope"), color))
    .collect()
});

pub(super) struct CodeBlock {
    language: Option<String>,
    text: String,
}

impl CodeBlock {
    pub(super) fn new(kind: CodeBlockKind<'_>) -> Self {
        let language = match kind {
            CodeBlockKind::Fenced(info) => info.split_whitespace().next().map(single_line),
            CodeBlockKind::Indented => None,
        };
        Self {
            language,
            text: String::new(),
        }
    }

    pub(super) fn push(&mut self, text: &str) {
        self.text.push_str(text);
    }

    pub(super) fn markdown(&self) -> Option<&str> {
        document::is_markdown(self.language.as_deref()?).then_some(self.text.as_str())
    }

    pub(super) fn render(
        self,
        width: usize,
        limit: usize,
        budget: &mut SyntaxBudget,
    ) -> Vec<Line<'static>> {
        self.render_in(CardFrame::new(width), limit, budget)
    }

    #[cfg(feature = "ui-lab")]
    pub(super) fn conversation(
        self,
        layout: CodeLayout,
        width: usize,
        limit: usize,
        budget: &mut SyntaxBudget,
    ) -> Vec<Line<'static>> {
        layout.render(
            &self.text,
            self.language.as_deref(),
            width,
            limit,
            budget,
            false,
        )
    }

    fn render_in(
        self,
        frame: CardFrame,
        limit: usize,
        budget: &mut SyntaxBudget,
    ) -> Vec<Line<'static>> {
        let limit = limit.saturating_add(1);
        let mut output = match self.language.as_deref() {
            None if self.text.is_empty() => return Vec::new(),
            None if !frame.bordered() => Vec::new(),
            language => vec![frame.code_title(language, self.text.lines().count())],
        };
        if output.len() == limit {
            return output;
        }
        output.extend(frame.padding_line().filter(|_| !self.text.is_empty()));
        let mut highlighter = self
            .language
            .as_deref()
            .filter(|_| !self.text.is_empty())
            .and_then(Highlighter::new);

        for line in self.text.split_inclusive('\n') {
            let remaining = limit - output.len();
            if remaining == 0 {
                return output;
            }
            let line = source_line(&mut highlighter, budget, line);
            output.extend(
                wrap_bounded(vec![line], frame.content_width(), remaining)
                    .into_iter()
                    .take(remaining)
                    .map(|line| frame.line(line)),
            );
        }
        if self.text.is_empty() && output.len() < limit {
            output.push(frame.line(Line::default()));
        } else if output.len() + 1 < limit {
            output.extend(frame.padding_line());
        }
        if frame.bordered() && output.len() < limit {
            output.push(frame.border('╰', '╯'));
        }
        output
    }
}

/// Source and Markdown share highlighting, wrapping and surface geometry in the lab.
#[cfg(feature = "ui-lab")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CodeLayout {
    Framed,
    Numbered,
    Ruled,
}

#[cfg(feature = "ui-lab")]
impl CodeLayout {
    pub(crate) fn script(self, source: &str, width: usize, limit: usize) -> Vec<Line<'static>> {
        let clean = crate::text::replace_tabs(&crate::text::terminal_text(source));
        self.render(
            &clean,
            Some("javascript"),
            width,
            limit,
            &mut SyntaxBudget::default(),
            true,
        )
    }

    fn render(
        self,
        text: &str,
        language: Option<&str>,
        width: usize,
        limit: usize,
        budget: &mut SyntaxBudget,
        script: bool,
    ) -> Vec<Line<'static>> {
        use crate::text::shorten;
        use crate::theme::{BACKGROUND, MUTED, TURN_RULE};
        use ratatui::style::Style;
        let width = width.max(1);
        let numbered = self == Self::Numbered;
        let ruled = self == Self::Ruled;
        let limit = limit.saturating_add(1);
        let mut syntax = language
            .filter(|_| !text.is_empty())
            .and_then(Highlighter::new);
        let source: Vec<_> = text
            .split_inclusive('\n')
            .take(limit)
            .map(|line| source_line(&mut syntax, budget, line))
            .collect();
        let count = source.len();
        let name = match language.unwrap_or("") {
            "javascript" | "js" => "JavaScript",
            "typescript" | "ts" => "TypeScript",
            "python" | "py" => "Python",
            "bash" => "Bash",
            "rust" => "Rust",
            "json" => "JSON",
            name => name,
        };
        if self == Self::Framed {
            return flow_code(source, if script { "" } else { name }, width, limit);
        }
        let frame = CardFrame::open_code(width);
        let room = frame.content_width();
        let label = shorten(name, room);
        let mut rows = Vec::new();
        let muted = Style::new().fg(MUTED);
        let edge = Style::new().fg(TURN_RULE);
        let mut body = if numbered && count > 1 {
            super::wrap_numbered(source, room, limit, 1, 0)
        } else {
            super::wrap_bounded(source, room, limit)
        };
        let multiline = body.len() > 1;
        if body.len() == 1
            && !script
            && !label.is_empty()
            && Line::raw(&label).width() + 3 + body[0].width() <= room
        {
            body[0]
                .spans
                .insert(0, Span::styled(format!("{label}   "), muted));
        } else if ruled {
            let mut line = Line::from(Span::styled(label, muted));
            let fill = width.saturating_sub(line.width() + 2);
            if fill > 0 {
                line.push_span(Span::styled(format!("  {}", "─".repeat(fill)), edge));
            }
            rows.push(line);
        } else {
            let mut heading = Line::from(Span::styled(label, muted));
            if numbered && count > 1 {
                crate::theme::append_line_count(&mut heading, room, count);
            }
            rows.push(frame.line(heading));
        }
        for line in body {
            if rows.len() >= limit {
                break;
            }
            let mut line = frame.line(line);
            if ruled {
                for span in &mut line.spans {
                    span.style = span.style.bg(BACKGROUND);
                }
            }
            rows.push(line);
        }
        if rows.len() < limit && multiline {
            rows.push(if ruled {
                Line::styled("─".repeat(width), edge)
            } else {
                frame.line(Line::default())
            });
        }
        rows
    }
}

/// Keep short commands on the text baseline. Multiline excerpts use a
/// small set of widths so adjacent snippets align as more output arrives.
#[cfg(feature = "ui-lab")]
fn flow_code(
    mut source: Vec<Line<'static>>,
    language: &str,
    width: usize,
    limit: usize,
) -> Vec<Line<'static>> {
    use crate::theme::MUTED;
    use unicode_width::UnicodeWidthStr;

    if source.is_empty() {
        return source;
    }
    let muted = Style::new().fg(MUTED);
    if let [line] = source.as_mut_slice() {
        let prefix = match language {
            "" => String::new(),
            "Bash" | "shell" | "sh" | "zsh" => {
                let text = line.to_string();
                if text.starts_with("$ ") || text.starts_with("# ") {
                    String::new()
                } else {
                    "$ ".to_owned()
                }
            }
            _ => format!("{language}   "),
        };
        if prefix.width() + line.width() <= width {
            line.style.bg = None;
            for span in &mut line.spans {
                span.style.bg = None;
            }
            if !prefix.is_empty() {
                line.spans.insert(0, Span::styled(prefix, muted));
            }
            return source;
        }
    }
    let longest = source.iter().map(Line::width).max().unwrap_or_default();
    let frame = [40, 72, 96]
        .into_iter()
        .take_while(|&size| size < width)
        .map(CardFrame::new)
        .find(|frame| longest <= frame.content_width())
        .unwrap_or_else(|| CardFrame::new(width));
    let mut rows = Vec::new();
    if frame.bordered() {
        rows.push(if language.is_empty() {
            frame.border('╭', '╮')
        } else {
            let label =
                crate::text::shorten(language, frame.title_width().min(frame.content_width()));
            frame.title_line(Line::styled(label, muted))
        });
    }
    let room = limit.saturating_sub(rows.len());
    if room > 0 {
        rows.extend(
            wrap_bounded(source, frame.content_width(), room)
                .into_iter()
                .take(room)
                .map(|line| frame.line(line)),
        );
    }
    if frame.bordered() && rows.len() < limit {
        rows.push(frame.border('╰', '╯'));
    }
    rows
}

fn source_line(
    highlighter: &mut Option<Highlighter>,
    budget: &mut SyntaxBudget,
    line: &str,
) -> Line<'static> {
    if let Some(parser) = highlighter {
        if budget.take(line.len()) {
            if let Some(spans) = parser.line(line) {
                return Line::from(spans);
            }
        }
        *highlighter = None;
    }
    Line::styled(
        line.strip_suffix('\n').unwrap_or(line).to_owned(),
        code_surface(),
    )
}

pub(crate) fn file_source(text: &str, language: &str) -> Vec<Line<'static>> {
    let clean = crate::text::replace_tabs(&crate::text::terminal_text(text));
    let mut highlighter = Highlighter::new(language);
    let mut budget = SyntaxBudget::default();
    clean
        .split_inclusive('\n')
        .map(|line| source_line(&mut highlighter, &mut budget, line))
        .collect()
}

#[derive(Debug, Clone, Copy)]
pub(super) struct SyntaxBudget {
    bytes: usize,
    lines: usize,
}

impl Default for SyntaxBudget {
    fn default() -> Self {
        Self {
            bytes: MAX_SYNTAX_BYTES,
            lines: MAX_SYNTAX_LINES,
        }
    }
}

impl SyntaxBudget {
    fn take(&mut self, bytes: usize) -> bool {
        if bytes > self.bytes.min(MAX_SYNTAX_LINE_BYTES) || self.lines == 0 {
            return false;
        }
        self.bytes -= bytes;
        self.lines -= 1;
        true
    }
}

struct Highlighter {
    parse: ParseState,
    scopes: ScopeStack,
}

impl Highlighter {
    fn new(language: &str) -> Option<Self> {
        let normalized = language.to_ascii_lowercase();
        let token = match normalized.as_str() {
            "shell" => "sh",
            "text" | "plaintext" | "txt" => return None,
            _ => &normalized,
        };
        let syntax = SYNTAXES.find_syntax_by_token(token)?;
        Some(Self {
            parse: ParseState::new(syntax),
            scopes: ScopeStack::new(),
        })
    }

    fn line(&mut self, line: &str) -> Option<Vec<Span<'static>>> {
        let content = line.strip_suffix('\n').unwrap_or(line);
        let source = if content.len() == line.len() {
            Cow::Owned(format!("{line}\n"))
        } else {
            Cow::Borrowed(line)
        };
        let mut spans = Vec::new();
        let mut start = 0;
        for (end, op) in self.parse.parse_line(&source, &SYNTAXES).ok()? {
            let end = end.min(content.len());
            if start < end {
                append(&mut spans, content.get(start..end)?, self.style());
            }
            self.scopes.apply(&op).ok()?;
            start = end;
        }
        if start < content.len() {
            append(&mut spans, content.get(start..)?, self.style());
        }
        Some(spans)
    }

    fn style(&self) -> Style {
        let color = self.scopes.scopes.iter().rev().find_map(|&actual| {
            SCOPES
                .iter()
                .find_map(|&(prefix, color)| prefix.is_prefix_of(actual).then_some(color))
        });
        code_surface().fg(color.unwrap_or(CODE_TEXT))
    }
}
