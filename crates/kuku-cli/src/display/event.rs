use kuku::event::{EventPayload, StoredEvent};

pub(crate) fn event_conversation(payload: &EventPayload) -> Option<&str> {
    match payload {
        EventPayload::ToolCall { conversation, .. }
        | EventPayload::ToolResult { conversation, .. } => conversation.as_deref(),
        EventPayload::ModelResponse { conversation, .. }
        | EventPayload::ModelError { conversation, .. }
        | EventPayload::PromptSnapshot { conversation, .. }
        | EventPayload::MessageUser { conversation, .. }
        | EventPayload::MessageAssistant { conversation, .. }
        | EventPayload::TurnStarted { conversation, .. }
        | EventPayload::TurnCompleted { conversation, .. }
        | EventPayload::TurnCancelled { conversation, .. }
        | EventPayload::TurnInterrupted { conversation, .. }
        | EventPayload::ModelRecovery { conversation, .. }
        | EventPayload::ContextSkills { conversation, .. } => Some(conversation.as_str()),
        EventPayload::Unknown(value) => value
            .get("agent")
            .and_then(|item| item.as_str())
            .or_else(|| value.get("conversation").and_then(|item| item.as_str()))
            .or_else(|| {
                value
                    .get("record")
                    .and_then(|record| record.get("address"))
                    .and_then(|item| item.as_str())
            })
            .or_else(|| {
                value
                    .get("record")
                    .and_then(|record| record.get("input"))
                    .and_then(|input| input.get("target"))
                    .and_then(|item| item.as_str())
            }),
        _ => None,
    }
}

fn is_session_envelope(payload: &EventPayload) -> bool {
    matches!(payload, EventPayload::SessionCreated { .. })
}

fn event_matches_conversation(payload: &EventPayload, conversation: &str) -> bool {
    match event_conversation(payload) {
        Some(value) => value == conversation,
        None => is_session_envelope(payload) || conversation == "main",
    }
}

pub fn filter_events_for_conversation<'a>(
    events: &'a [StoredEvent],
    conversation: &str,
) -> Vec<&'a StoredEvent> {
    events
        .iter()
        .filter(|event| event_matches_conversation(&event.payload, conversation))
        .collect()
}

pub fn render_event_brief(event: &StoredEvent, verbose: bool) -> String {
    let mut line = format!("evt:{} | {}", event.id, event.payload.kind_name());
    let details = event_details(&event.payload, verbose);
    if !details.is_empty() {
        line.push_str(" | ");
        line.push_str(&details);
    }
    line
}

fn event_details(payload: &EventPayload, verbose: bool) -> String {
    match payload {
        EventPayload::MessageUser { text, .. } => text.chars().take(60).collect(),
        EventPayload::ContextSources {
            request_id,
            project_instruction_sources,
            memory_sources,
            ..
        } => {
            if verbose {
                format!(
                    "req={request_id}  project={}  memory={}",
                    project_instruction_sources.len(),
                    memory_sources.len()
                )
            } else {
                format!(
                    "project={}  memory={}",
                    project_instruction_sources.len(),
                    memory_sources.len()
                )
            }
        }
        EventPayload::ModelResponse { text, .. } => {
            let preview: String = text.chars().take(60).collect();
            preview
        }
        EventPayload::ModelRecovery {
            from_request_id,
            to_request_id,
            attempt,
            max_attempts,
            ..
        } => format!(
            "from={from_request_id}  retry={to_request_id}  attempt={attempt}/{max_attempts}"
        ),
        EventPayload::ContextSkills {
            catalog_id,
            bootstrap_loaded,
            ..
        } => format!(
            "snapshot={catalog_id}  bootstrap_loaded={}",
            bootstrap_loaded.len()
        ),
        EventPayload::ToolCall {
            tool,
            args,
            tool_call_id,
            ..
        } => {
            let path_or_cmd = args
                .get("path")
                .or_else(|| args.get("program"))
                .or_else(|| args.get("command"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if verbose {
                format!("{tool} {path_or_cmd}  id={tool_call_id}")
            } else {
                format!("{tool} {path_or_cmd}")
            }
        }
        EventPayload::ToolResult {
            tool_call_id,
            status,
            summary,
            ..
        } => {
            if verbose {
                format!("{status}  {summary}  id={tool_call_id}")
            } else {
                format!("{status}  {summary}")
            }
        }
        EventPayload::PermissionRequested {
            tool,
            risk,
            candidate,
            source,
            ..
        } => {
            if verbose {
                format!("request  {tool}  {risk}  {candidate}  source={source}")
            } else {
                format!("request  {tool}  {risk}  {candidate}")
            }
        }
        EventPayload::PermissionAllow {
            tool,
            scope,
            matcher,
            ..
        } => {
            format!("allow  {tool}  {scope}  {matcher}")
        }
        EventPayload::PermissionDeny {
            tool,
            reason,
            source,
            ..
        } => {
            if verbose {
                format!("deny  {tool}  {source}  {reason}")
            } else {
                format!("deny  {tool}  {reason}")
            }
        }
        EventPayload::Handoff {
            summary,
            keep_turns,
            ..
        } => {
            let preview: String = summary.chars().take(60).collect();
            if verbose {
                format!("handoff  keep_turns={keep_turns}  {preview}")
            } else {
                format!("handoff  {preview}")
            }
        }
        EventPayload::TurnCancelled {
            conversation,
            turn,
            reason,
            ..
        }
        | EventPayload::TurnInterrupted {
            conversation,
            turn,
            reason,
            ..
        } => {
            if verbose {
                format!("{conversation}  turn={turn}  {reason}")
            } else {
                format!("turn={turn}  {reason}")
            }
        }
        EventPayload::Unknown(value) => render_unknown_event_details(value, verbose),
        _ => String::new(),
    }
}

fn render_unknown_event_details(value: &serde_json::Value, verbose: bool) -> String {
    let kind = value
        .get("kind")
        .and_then(|item| item.as_str())
        .unwrap_or("unknown");

    match kind {
        "runtime.operation" => {
            let record = &value["record"];
            let agent = record["address"].as_str().unwrap_or("?");
            match record["operation"].as_str() {
                Some("memory_learning") => format!("{agent}  memory_learning"),
                Some("memory_mode") => {
                    format!(
                        "{agent}  memory_mode={}",
                        record["mode"].as_str().unwrap_or("?")
                    )
                }
                Some("memory_updated") => {
                    let mut details = format!("{agent}  memory_updated");
                    for update in record["updates"].as_array().into_iter().flatten() {
                        let edit = &update["change"]["edit"];
                        let status = update["status"].as_str().unwrap_or("?");
                        let summary = update["detail"]
                            .as_str()
                            .or_else(|| edit["after"].as_str())
                            .or_else(|| edit["before"].as_str())
                            .unwrap_or("");
                        details.push_str(&format!("  {status}"));
                        if let Some(scope) = edit["scope"].as_str() {
                            details.push_str(&format!(" ({scope})"));
                        }
                        if verbose && let Some(id) = update["id"].as_str() {
                            details.push_str(&format!(" id={id}"));
                        }
                        if !summary.is_empty() {
                            details.push(' ');
                            details.extend(summary.chars().filter(|c| !c.is_control()).take(80));
                        }
                    }
                    details
                }
                _ => String::new(),
            }
        }
        "turn.cancelled" | "turn.interrupted" => {
            let conversation = value
                .get("conversation")
                .and_then(|item| item.as_str())
                .unwrap_or("");
            let turn = value
                .get("turn")
                .and_then(|item| item.as_u64())
                .unwrap_or(0);
            let reason = value
                .get("reason")
                .and_then(|item| item.as_str())
                .unwrap_or("");
            if verbose {
                format!("{conversation}  turn={turn}  {reason}")
            } else {
                format!("turn={turn}  {reason}")
            }
        }
        _ => String::new(),
    }
}

pub fn derive_final_output(events: &[StoredEvent]) -> Option<String> {
    derive_final_output_for_conversation(events, "main")
}

pub fn derive_final_output_for_conversation(
    events: &[StoredEvent],
    conversation: &str,
) -> Option<String> {
    let filtered = kuku::context::revert::filter_rolled_back_events(events);
    let final_turn = filtered
        .iter()
        .rev()
        .find_map(|event| match &event.payload {
            EventPayload::TurnCompleted {
                conversation: event_conversation,
                turn,
                ..
            } if event_conversation == conversation => Some(*turn),
            _ => None,
        })?;

    filtered
        .iter()
        .rev()
        .find_map(|event| match &event.payload {
            EventPayload::ModelResponse { turn, text, .. }
                if conversation == "main" && *turn == final_turn =>
            {
                Some(text.clone())
            }
            EventPayload::MessageAssistant {
                conversation: event_conversation,
                turn,
                text,
                ..
            } if event_conversation == conversation && *turn == final_turn => Some(text.clone()),
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use super::{derive_final_output, render_event_brief};
    use kuku::event::{EventPayload, StoredEvent};

    #[test]
    fn memory_event_brief_distinguishes_saves_from_failures() {
        let event = StoredEvent {
            id: 5,
            payload: EventPayload::Unknown(serde_json::json!({
                "kind":"runtime.operation",
                "record":{"operation":"memory_updated","address":"main","updates":[
                    {"status":"saved","id":"a","change":{"edit":{"scope":"project","after":"Include median"}}},
                    {"status":"failed","id":"b","detail":"Write failed"}
                ]}
            })),
        };
        let brief = render_event_brief(&event, false);
        assert!(brief.contains("main  memory_updated  saved (project) Include median"));
        assert!(brief.contains("failed Write failed"));
        assert!(render_event_brief(&event, true).contains("id=a"));
    }

    #[test]
    fn render_skill_catalog_reference_without_guessing_inventory_size() {
        let event = StoredEvent {
            id: 1,
            payload: EventPayload::ContextSkills {
                conversation: "main".into(),
                turn: 1,
                ts: "t".into(),
                catalog_id: "1234abcd".into(),
                bootstrap_loaded: Vec::new(),
            },
        };
        for verbose in [false, true] {
            let rendered = render_event_brief(&event, verbose);
            assert!(rendered.contains("snapshot=1234abcd"));
            assert!(!rendered.contains("skills=0"));
        }
    }

    #[test]
    fn derive_final_output_uses_last_model_response_before_turn_end() {
        let events = vec![
            StoredEvent {
                id: 1,
                payload: EventPayload::TurnStarted {
                    conversation: "main".to_string(),
                    turn: 1,
                    ts: "t0".to_string(),
                },
            },
            StoredEvent {
                id: 2,
                payload: EventPayload::ModelResponse {
                    conversation: "main".into(),
                    turn: 1,
                    ts: "t1".to_string(),
                    request_id: "req_1".to_string(),
                    text: "tool phase".to_string(),
                    thinking: None,
                    input_tokens_total: Some(5),
                    output_tokens_total: None,
                    stop_reason: None,
                },
            },
            StoredEvent {
                id: 2,
                payload: EventPayload::ToolCall {
                    turn: 1,
                    ts: "t2".to_string(),
                    conversation: None,
                    tool_call_id: "tool_1".to_string(),
                    request_id: "req_1".to_string(),
                    index: 0,
                    tool: "read_file".to_string(),
                    args: serde_json::json!({"path": "README.md"}),
                },
            },
            StoredEvent {
                id: 3,
                payload: EventPayload::ModelResponse {
                    conversation: "main".into(),
                    turn: 1,
                    ts: "t3".to_string(),
                    request_id: "req_2".to_string(),
                    text: "final answer".to_string(),
                    thinking: None,
                    input_tokens_total: Some(7),
                    output_tokens_total: None,
                    stop_reason: None,
                },
            },
            StoredEvent {
                id: 4,
                payload: EventPayload::TurnCompleted {
                    conversation: "main".to_string(),
                    turn: 1,
                    ts: "t4".to_string(),
                },
            },
        ];

        assert_eq!(
            derive_final_output(&events).as_deref(),
            Some("final answer")
        );
    }

    #[test]
    fn render_event_brief_supports_fact_only_permission_and_handoff_events() {
        let allow = StoredEvent {
            id: 1,
            payload: EventPayload::PermissionAllow {
                turn: 1,
                ts: "t".to_string(),
                tool_call_id: "tool_1".to_string(),
                tool: "run_command".to_string(),
                scope: "session".to_string(),
                matcher: "run_command(cargo test *)".to_string(),
                source: "host".to_string(),
            },
        };
        let handoff = StoredEvent {
            id: 2,
            payload: EventPayload::Handoff {
                turn: 2,
                ts: "t".to_string(),
                request_id: "req_2".to_string(),
                summary: "carry forward".to_string(),
                keep_turns: 2,
            },
        };

        assert!(render_event_brief(&allow, true).contains("allow  run_command  session"));
        assert!(render_event_brief(&handoff, true).contains("keep_turns=2"));
    }
}
