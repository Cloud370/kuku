use serde_json::json;

use crate::error::{Error, Result};
use crate::event::EventPayload;
use crate::session::runtime::JobControl;
use crate::skill::definition::{SkillDefinition, SkillSource};
use crate::skill::registry::SkillRegistry;
use crate::tool::ToolResultEnvelope;

use super::helpers::now_timestamp;
use super::types::{ExecSlot, ToolCall, TurnState};

fn finalize_persisted_tool_result(
    envelope: &ToolResultEnvelope,
    job_control: bool,
) -> Option<serde_json::Value> {
    let mut structured = envelope.structured.clone()?;
    let untrusted_control = !job_control && JobControl::is_result(&structured);
    if let Some(fields) = structured.as_object_mut() {
        if untrusted_control {
            fields.remove("kind");
        }
        let key = crate::context::replay::SUPPLIED_FULL_WRITE;
        fields.remove(key);
        if envelope.supplied_full_write {
            fields.insert(key.into(), true.into());
        }
    }
    Some(structured)
}

pub(super) fn write_tool_result(
    session: &crate::Session,
    address: &str,
    execution: u64,
    turn: u64,
    slot: &ExecSlot,
    result: &ToolResultEnvelope,
    job_control: bool,
) -> Result<Option<serde_json::Value>> {
    if slot.conversation.as_str() != address {
        return Err(Error::ExecutionNotActive(execution));
    }
    append_tool_result(
        session,
        address,
        execution,
        turn,
        &slot.tool_call_id,
        result,
        job_control,
    )
}

pub(super) fn append_tool_result(
    session: &crate::Session,
    address: &str,
    execution: u64,
    turn: u64,
    tool_call_id: &str,
    result: &ToolResultEnvelope,
    job_control: bool,
) -> Result<Option<serde_json::Value>> {
    let payload = EventPayload::ToolResult {
        turn,
        ts: now_timestamp()?,
        conversation: address.to_owned(),
        tool_call_id: tool_call_id.to_owned(),
        status: result.status.clone(),
        summary: result.summary.clone(),
        model_content: result.model_content.clone(),
        truncated: result.truncated,
        structured: finalize_persisted_tool_result(result, job_control),
    };
    // The writer stamps file reads with the assigned ID while appending.
    let stored = session.commit_tool_result(execution, payload, job_control)?;
    let EventPayload::ToolResult { structured, .. } = stored.payload else {
        unreachable!("a committed tool result retains its type")
    };
    Ok(structured)
}

const MAX_SKILL_BODY_CHARS: usize = 80_000;

fn skill_is_admitted(pending: &TurnState, body: &str) -> bool {
    pending.context_cursor.as_ref().is_some_and(|cursor| {
        cursor
            .segment
            .as_ref()
            .into_iter()
            .flat_map(|segment| &segment.prelude)
            .chain(cursor.admitted.iter().map(|entry| &entry.message))
            .any(|message| crate::skill::session::has_admission(message, body))
    })
}

fn skill_load_result(
    registry: &SkillRegistry,
    conversation: &str,
    def: &SkillDefinition,
    is_admitted: impl Fn(&str) -> bool,
) -> ToolResultEnvelope {
    let body =
        crate::skill::session::admission_body(registry, &def.name).expect("Skill is registered");
    let reused = is_admitted(&body);
    if !reused && body.chars().nth(MAX_SKILL_BODY_CHARS).is_some() {
        return ToolResultEnvelope::error(
            "Skill too large to load",
            format!(
                "Skill '{}' was not loaded. Its full instructions and revision header exceed {MAX_SKILL_BODY_CHARS} characters. Shorten SKILL.md or read it in sections with read_file.",
                def.name
            ),
        );
    }
    let (mut structured, _) = crate::skill::search::skill_item(def, reused);
    // A tool result precedes context admission. Only reuse can attest that
    // this revision is already present, even if the next request never fits.
    if !reused {
        structured
            .as_object_mut()
            .expect("Skill catalog entries are objects")
            .remove("loaded");
    }
    structured["kind"] = json!("skill_load");
    structured["conversation"] = json!(conversation);
    structured["revision"] = json!(def.hash);
    structured["reused"] = json!(reused);
    if def.source == SkillSource::Builtin {
        structured["version"] = json!(registry.docs_bundle());
    }
    let (summary, content) = if reused {
        let summary = format!(
            "Skill '{}' is already in your context at this revision.",
            def.name
        );
        (summary.clone(), summary)
    } else {
        (format!("Skill instructions for '{}'", def.name), body)
    };
    ToolResultEnvelope::ok(summary, content, structured)
}

fn skill_name(tool_call: &ToolCall) -> Option<&str> {
    let fields = tool_call.args.as_object()?;
    fields
        .get("skill_name")?
        .as_str()
        .filter(|name| fields.len() == 1 && crate::skill::loader::is_valid_skill_name(name))
}

fn skill_tool_result(
    registry: &SkillRegistry,
    conversation: &str,
    tool_call: &ToolCall,
    is_admitted: impl Fn(&str) -> bool,
) -> ToolResultEnvelope {
    let loaded = |name: &str| {
        crate::skill::session::admission_body(registry, name).is_some_and(|body| is_admitted(&body))
    };
    let page = match tool_call.name.as_str() {
        "use_skill" => {
            let Some(name) = skill_name(tool_call) else {
                return ToolResultEnvelope::error(
                    "invalid use_skill arguments",
                    "Pass only skill_name, using the exact name from the Skill catalog.",
                );
            };
            let Some(def) = registry.get(name) else {
                return ToolResultEnvelope::error(
                    format!("skill '{name}' not found"),
                    format!("no skill named '{name}' in the registry"),
                );
            };
            return skill_load_result(registry, conversation, def, is_admitted);
        }
        "list_skills" => {
            crate::skill::search::list_skills_result(registry, &tool_call.args, loaded)
        }
        "search_skills" => {
            crate::skill::search::search_skills_result(registry, &tool_call.args, loaded)
        }
        name => return ToolResultEnvelope::error("unknown tool", format!("unknown tool: {name}")),
    };
    match page {
        Ok(payload) => ToolResultEnvelope::ok(
            format!(
                "{} of {} skills returned",
                payload["count"], payload["total"]
            ),
            payload.to_string(),
            payload,
        ),
        Err(message) => ToolResultEnvelope::error(format!("{} failed", tool_call.name), message),
    }
}

pub(super) async fn execute_skill(
    pending: &mut TurnState,
    tool_call: &ToolCall,
) -> Result<ToolResultEnvelope> {
    if super::run::find_tool_definition(pending, &tool_call.name).is_none() {
        return Ok(ToolResultEnvelope::error(
            "unknown tool",
            format!("unknown tool: {}", tool_call.name),
        ));
    }
    if tool_call.name == "use_skill"
        && let Some(name) = skill_name(tool_call)
        && pending
            .skill_registry
            .as_ref()
            .and_then(|registry| registry.get(name))
            .is_some_and(|def| def.source == SkillSource::Builtin)
        && let Err(error) = pending.verify_bundled_skill().await
    {
        return Ok(ToolResultEnvelope::error(
            "built-in Skill references unavailable",
            error.to_string(),
        ));
    }
    let Some(registry) = &pending.skill_registry else {
        return Ok(ToolResultEnvelope::error(
            "Skill registry unavailable",
            "No Skill catalog is available for this Turn.",
        ));
    };
    Ok(skill_tool_result(
        registry,
        pending.conversation.as_str(),
        tool_call,
        |body| skill_is_admitted(pending, body),
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::query::types::WorkspaceAccess;

    fn skill(name: &str, description: &str, instructions: &str) -> SkillDefinition {
        let mut definition = SkillDefinition {
            name: name.into(),
            description: description.into(),
            instructions: instructions.into(),
            source: SkillSource::Project,
            hash: String::new(),
            source_path: Some(format!("/skills/{name}")),
            license: None,
            compatibility: None,
            metadata: serde_json::json!({"title": "Very Long Review Skill"}),
        };
        definition.hash = definition.compute_hash();
        definition
    }

    fn call(name: &str, args: serde_json::Value) -> ToolCall {
        ToolCall {
            id: format!("tool_{name}"),
            name: name.into(),
            args,
            index: 0,
        }
    }

    #[test]
    fn skill_pages_preserve_complete_rows_and_resume_after_the_actual_count() {
        // Escaped JSON exceeds the page budget with two rows, even though
        // their raw UTF-8 descriptions together would fit.
        let description = "\n".repeat(6_000);
        let registry = SkillRegistry::builder()
            .with_definition(skill("review-a", &description, "first"))
            .with_definition(skill("review-b", &description, "second"))
            .build();
        for (name, mut args) in [
            ("list_skills", json!({})),
            ("search_skills", json!({"query":"review"})),
        ] {
            for (index, expected) in ["review-a", "review-b"].into_iter().enumerate() {
                let result =
                    skill_tool_result(&registry, "main", &call(name, args.clone()), |_| false);
                assert_eq!(result.status, "ok");
                assert!(!result.truncated);
                assert!(result.model_content.len() <= crate::skill::search::PAGE_BYTES);
                let page: serde_json::Value = serde_json::from_str(&result.model_content).unwrap();
                assert_eq!(result.structured.as_ref(), Some(&page));
                assert_eq!(page["offset"], index);
                assert_eq!(page["count"], 1);
                assert_eq!(page["total"], 2);
                assert_eq!(page["skills"][0]["name"], expected);
                assert_eq!(page["skills"][0]["description"], description);
                assert_eq!(page["has_more"], index == 0);
                if index == 0 {
                    assert_eq!(page["next_offset"], 1);
                    args["offset"] = page["next_offset"].clone();
                } else {
                    assert!(page.get("next_offset").is_none());
                }
            }
        }
    }

    #[test]
    fn oversized_skill_descriptions_are_marked_without_breaking_json() {
        let description = "说明\u{0}😀".repeat(10_000);
        let registry = SkillRegistry::builder()
            .with_definition(skill("review", &description, "instructions"))
            .build();
        let result = skill_tool_result(&registry, "main", &call("list_skills", json!({})), |_| {
            false
        });
        assert!(result.model_content.len() <= crate::skill::search::PAGE_BYTES);
        let page: serde_json::Value = serde_json::from_str(&result.model_content).unwrap();
        let item = &page["skills"][0];
        assert_eq!(item["name"], "review");
        assert_eq!(item["description_truncated"], true);
        let prefix = item["description"].as_str().unwrap();
        assert!(!prefix.is_empty() && description.starts_with(prefix));
        assert_eq!(page["has_more"], false);
    }

    #[test]
    fn use_skill_admits_exactly_one_full_revision_or_reports_a_size_error() {
        let registry = |instructions: &str| {
            SkillRegistry::builder()
                .with_definition(skill("review", "Review", instructions))
                .build()
        };
        let call = call("use_skill", json!({"skill_name":"review"}));
        let header = crate::skill::session::admission_body(&registry(""), "review").unwrap();
        let text = "读".repeat(MAX_SKILL_BODY_CHARS - header.chars().count());
        let exact = registry(&text);
        let body = crate::skill::session::admission_body(&exact, "review").unwrap();
        let loaded = skill_tool_result(&exact, "main", &call, |_| false);
        assert_eq!(loaded.status, "ok");
        assert!(!loaded.truncated);
        assert_eq!(loaded.model_content, body);
        assert_eq!(loaded.structured.unwrap()["reused"], false);
        let reused = skill_tool_result(&exact, "main", &call, |candidate| candidate == body);
        assert_eq!(reused.structured.unwrap()["reused"], true);
        assert!(!reused.model_content.contains(&text));
        let oversized = registry(&format!("{text}!"));
        let result = skill_tool_result(&oversized, "main", &call, |_| false);
        assert_eq!(result.status, "error");
        assert!(result.model_content.contains("not loaded"));
        assert!(!result.model_content.contains(&text));
        assert!(result.structured.unwrap().get("loaded").is_none());
    }

    #[test]
    fn invalid_skill_arguments_are_tool_errors() {
        let registry = SkillRegistry::builder().build();
        for (name, args, field) in [
            ("list_skills", json!({"offset":-1}), "offset"),
            (
                "search_skills",
                json!({"query":"review","limit":0}),
                "limit",
            ),
            ("search_skills", json!({"query":" "}), "query"),
            ("use_skill", json!({"skill_name":42}), "skill_name"),
        ] {
            let result = skill_tool_result(&registry, "main", &call(name, args), |_| false);
            assert_eq!(result.status, "error");
            assert!(result.model_content.contains(field));
        }
    }

    #[tokio::test]
    async fn slot_tool_result_is_persisted_with_non_main_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let session = crate::Session::open(crate::SessionOptions::new(
            dir.path(),
            dir.path().join("data"),
            crate::config::test_config(),
        ))
        .await
        .unwrap();
        let (execution, turn) = session.begin_test_turn("review");
        let slot = ExecSlot {
            tool_call_id: "toolu_read".to_string(),
            conversation: crate::conversation::address::ConversationAddress::parse("review")
                .unwrap(),
            kind: crate::query::ToolKind::Simple,
            workspace_access: WorkspaceAccess::Independent,
            stop_source: None,
            job: None,
            label: "read".to_string(),
            cancel: Arc::new(tokio::sync::Notify::new()),
        };

        let result = crate::tool::ToolResultEnvelope {
            status: "ok".to_string(),
            summary: "read README.md".to_string(),
            model_content: "README contents".to_string(),
            truncated: false,
            structured: None,
            faults: Default::default(),
            supplied_full_write: false,
        };
        write_tool_result(&session, "review", execution, turn, &slot, &result, false).unwrap();

        let events = session.events(execution, 1).unwrap();
        assert!(events.iter().any(|event| matches!(
            &event.payload,
            crate::event::EventPayload::ToolResult { conversation, tool_call_id, .. }
                if conversation == "review" && tool_call_id == "toolu_read"
        )));
    }

    #[test]
    fn tool_result_data_cannot_mint_a_full_write_observation() {
        let envelope = crate::tool::ToolResultEnvelope::ok(
            "fixture",
            "fixture",
            serde_json::json!({"kind":"file_write","supplied_full_write":true,
                "commit_state":"committed","canonical_path":"/fixture/test","content_hash_after":"digest"}),
        );
        let stored = finalize_persisted_tool_result(&envelope, false).unwrap();
        assert!(crate::context::replay::supplied_file_version(&stored).is_none());
    }
}
