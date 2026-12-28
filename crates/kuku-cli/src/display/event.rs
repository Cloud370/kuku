use kuku::event::{EventPayload, StoredEvent};

fn is_session_envelope(payload: &EventPayload) -> bool {
    matches!(payload, EventPayload::SessionCreated { .. })
}

fn event_matches_conversation(payload: &EventPayload, conversation: &str) -> bool {
    match payload.agent_address() {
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
        EventPayload::ModelResponse { text, .. } => text.chars().take(60).collect(),
        EventPayload::ContextSkills { catalog_id, .. } => format!("snapshot={catalog_id}"),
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
        EventPayload::PermissionAllow { tool, source, .. } => {
            if verbose {
                format!("allow  {tool}  {source}")
            } else {
                format!("allow  {tool}")
            }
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
        EventPayload::TurnCancelled {
            conversation,
            turn,
            stop_source,
            ..
        } => {
            let source = stop_source.as_str();
            if verbose {
                format!("{conversation}  turn={turn}  stop_source={source}")
            } else {
                format!("turn={turn}  stop_source={source}")
            }
        }
        EventPayload::TurnInterrupted {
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
        EventPayload::Unknown(value) => match payload.completed_turn() {
            Some((agent, turn)) => format!("{agent}  turn={turn}  completed"),
            None => render_unknown_event_details(value, verbose),
        },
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
                        details.push_str(&format!("  {status}"));
                        if let Some(scope) = edit["scope"].as_str() {
                            details.push_str(&format!(" ({scope})"));
                        }
                        if verbose && let Some(id) = update["id"].as_str() {
                            details.push_str(&format!(" id={id}"));
                        }
                        let mut append = |prefix: &str, text: &str| {
                            details.push_str(prefix);
                            details.extend(text.chars().filter(|c| !c.is_control()).take(80));
                        };
                        match (edit["before"].as_str(), edit["after"].as_str()) {
                            (Some(before), Some(after)) => {
                                append(" ", before);
                                append(" → ", after);
                            }
                            (Some(before), None) => append(" remove ", before),
                            (None, Some(after)) => append(" ", after),
                            (None, None) => {}
                        }
                        if verbose && let Some(reason) = update["detail"].as_str() {
                            append(" · ", reason);
                        }
                    }
                    details
                }
                _ => String::new(),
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
    kuku::context::revert::filter_rolled_back_events(events)
        .into_iter()
        .rev()
        .find_map(|event| match &event.payload {
            EventPayload::Unknown(value)
                if event
                    .payload
                    .completed_turn()
                    .is_some_and(|(agent, _)| agent == conversation) =>
            {
                value["record"]["output"].as_str().map(str::to_owned)
            }
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use super::{derive_final_output, render_event_brief};
    use kuku::event::{EventPayload, StoredEvent};

    #[test]
    fn memory_event_brief_distinguishes_saves_from_proposals_and_removals() {
        let event = StoredEvent {
            id: 5,
            payload: EventPayload::Unknown(serde_json::json!({
                "kind":"runtime.operation",
                "record":{"operation":"memory_updated","address":"main","updates":[
                    {"status":"saved","id":"a","change":{"edit":{"scope":"project","after":"Include median"}}},
                    {"status":"suggested","id":"b","detail":"Check preference",
                     "change":{"edit":{"scope":"global","before":"Concise","after":"Detailed"}}},
                    {"status":"saved","id":"c","change":{"edit":{"scope":"project","before":"Old note"}}}
                ]}
            })),
        };
        let brief = render_event_brief(&event, false);
        assert!(brief.contains("main  memory_updated  saved (project) Include median"));
        assert!(brief.contains("suggested (global) Concise → Detailed"));
        assert!(brief.contains("saved (project) remove Old note"));
        let verbose = render_event_brief(&event, true);
        assert!(verbose.contains("id=a"));
        assert!(verbose.contains("Check preference"));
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
            },
        };
        for verbose in [false, true] {
            let rendered = render_event_brief(&event, verbose);
            assert!(rendered.contains("snapshot=1234abcd"));
            assert!(!rendered.contains("skills=0"));
        }
    }

    #[test]
    fn derive_final_output_uses_only_the_committed_answer() {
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
                    stop_reason: kuku::event::ModelStopReason::EndTurn,
                },
            },
            StoredEvent {
                id: 2,
                payload: EventPayload::ToolCall {
                    turn: 1,
                    ts: "t2".to_string(),
                    conversation: "main".into(),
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
                    text: "candidate answer".to_string(),
                    thinking: None,
                    input_tokens_total: Some(7),
                    output_tokens_total: None,
                    stop_reason: kuku::event::ModelStopReason::EndTurn,
                },
            },
            StoredEvent {
                id: 4,
                payload: EventPayload::Unknown(serde_json::json!({
                    "id":4, "ts":"t4", "kind":"runtime.operation",
                    "record":{"operation":"turn_settled","address":"main","turn":1,
                        "status":"idle","output":"final answer"}
                })),
            },
        ];

        assert_eq!(derive_final_output(&events[..events.len() - 1]), None);
        assert_eq!(
            derive_final_output(&events).as_deref(),
            Some("final answer")
        );
    }

    #[test]
    fn render_permission_decisions_with_source_and_denial_reason() {
        let allow = StoredEvent {
            id: 1,
            payload: EventPayload::PermissionAllow {
                turn: 1,
                ts: "t".to_string(),
                tool_call_id: "tool_1".to_string(),
                tool: "run_command".to_string(),
                source: "host".to_string(),
            },
        };
        let deny = StoredEvent {
            id: 2,
            payload: EventPayload::PermissionDeny {
                turn: 1,
                ts: "t".into(),
                tool_call_id: "tool_2".into(),
                tool: "run_command".into(),
                reason: "read only".into(),
                source: "host".into(),
            },
        };

        assert!(render_event_brief(&allow, false).ends_with("allow  run_command"));
        assert!(render_event_brief(&allow, true).ends_with("allow  run_command  host"));
        assert!(render_event_brief(&deny, false).ends_with("deny  run_command  read only"));
        assert!(render_event_brief(&deny, true).ends_with("deny  run_command  host  read only"));
    }
}
