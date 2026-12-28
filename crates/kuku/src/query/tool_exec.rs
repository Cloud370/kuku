use serde_json::json;

use crate::error::{Error, Result};
use crate::event::EventPayload;
use crate::provider::types::ProviderToolCall;
use crate::session::runtime::JobControl;
use crate::skill::definition::{SkillDefinition, SkillSource};
use crate::skill::registry::SkillRegistry;
use crate::tool::ToolResultEnvelope;

use super::helpers::now_timestamp;
use super::types::{ExecSlot, TurnState};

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

fn json_result(summary: String, payload: serde_json::Value) -> Result<ToolResultEnvelope> {
    Ok(ToolResultEnvelope::ok(
        summary,
        serde_json::to_string_pretty(&payload)?,
        payload,
    ))
}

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
    let mut structured = json!({
        "kind": "skill_load",
        "conversation": conversation,
        "name": def.name,
        "description": def.description,
        "skill_directory": def.source_path,
        "source": def.source.as_str(),
        "revision": def.hash,
        "loaded": true,
        "reused": reused,
    });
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
        (format!("loaded skill: {}", def.name), body)
    };
    ToolResultEnvelope::ok(summary, content, structured)
}

fn skill_name(tool_call: &ProviderToolCall) -> &str {
    tool_call.args["skill_name"].as_str().unwrap_or_default()
}

fn skill_tool_result(
    registry: &SkillRegistry,
    conversation: &str,
    tool_call: &ProviderToolCall,
    max_result_chars: usize,
    is_admitted: impl Fn(&str) -> bool,
) -> Result<ToolResultEnvelope> {
    let loaded = |name: &str| {
        crate::skill::session::admission_body(registry, name).is_some_and(|body| is_admitted(&body))
    };
    let mut result = match tool_call.name.as_str() {
        "use_skill" => {
            let name = skill_name(tool_call);
            let Some(def) = registry.get(name) else {
                return Ok(ToolResultEnvelope::error(
                    format!("skill '{name}' not found"),
                    format!("no skill named '{name}' in the registry"),
                ));
            };
            skill_load_result(registry, conversation, def, is_admitted)
        }
        "list_skills" => {
            let payload =
                crate::skill::search::list_skills_result(registry, &tool_call.args, loaded);
            let count = payload["skills"].as_array().map_or(0, Vec::len);
            json_result(format!("{count} skills returned"), payload)?
        }
        "search_skills" => {
            let payload =
                crate::skill::search::search_skills_result(registry, &tool_call.args, loaded);
            let count = payload["skills"].as_array().map_or(0, Vec::len);
            json_result(format!("{count} skill matches returned"), payload)?
        }
        name => {
            return Ok(ToolResultEnvelope::error(
                "unknown tool",
                format!("unknown tool: {name}"),
            ));
        }
    };
    if let Some((end, _)) = result.model_content.char_indices().nth(max_result_chars) {
        result.model_content.truncate(end);
        result.truncated = true;
    }
    Ok(result)
}

pub(super) async fn execute_skill(
    pending: &mut TurnState,
    tool_call: &ProviderToolCall,
) -> Result<ToolResultEnvelope> {
    let Some(definition) = super::run::find_tool_definition(pending, &tool_call.name) else {
        return Ok(ToolResultEnvelope::error(
            "unknown tool",
            format!("unknown tool: {}", tool_call.name),
        ));
    };
    let max_result_chars = definition.max_result_chars;
    if tool_call.name == "use_skill"
        && pending
            .skill_registry
            .as_ref()
            .and_then(|registry| registry.get(skill_name(tool_call)))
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
    skill_tool_result(
        registry,
        pending.conversation.as_str(),
        tool_call,
        max_result_chars,
        |body| skill_is_admitted(pending, body),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::query::types::WorkspaceAccess;

    fn skill_registry() -> SkillRegistry {
        let mut definition = SkillDefinition {
            name: "review".to_string(),
            description: "D".repeat(200),
            instructions: "I".repeat(500),
            source: SkillSource::Project,
            hash: String::new(),
            source_path: Some("/skills/review".to_string()),
            license: None,
            compatibility: None,
            metadata: serde_json::json!({"title": "Very Long Review Skill"}),
        };
        definition.hash = definition.compute_hash();
        SkillRegistry::builder().with_definition(definition).build()
    }

    #[test]
    fn skill_results_obey_the_selected_tool_limit() {
        let registry = skill_registry();
        for (name, args, limit) in [
            ("use_skill", json!({"skill_name":"review"}), 40),
            ("list_skills", json!({}), 30),
            ("search_skills", json!({"query":"review"}), 30),
        ] {
            let call = ProviderToolCall {
                id: format!("tool_{name}"),
                name: name.into(),
                args,
                index: 0,
            };
            let result = skill_tool_result(&registry, "main", &call, limit, |_| false).unwrap();
            assert_eq!(result.status, "ok");
            assert!(result.truncated, "{name} should be truncated");
            assert_eq!(result.model_content.chars().count(), limit);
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
