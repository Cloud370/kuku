use super::{
    CheckpointFileChanges, ContextCursor, MAX_CACHED_FILE_SNAPSHOTS, MAX_SELECTION_BYTES_FACTOR,
    MessageOrigin, ProviderCapabilities, StartupCache, project_source, read_agent_events,
    read_frozen_catalog,
};
use crate::context::{CanonicalMessage, MessageBlock, ToolResult};
use crate::conversation::address::ConversationAddress;
use crate::event::types::MessageDelivery;
use crate::event::{EventPayload, EventStore, ModelStopReason, StoredEvent};
use serde_json::json;
use sha2::{Digest, Sha256};

fn delivery(command_id: impl Into<String>, steering: bool) -> MessageDelivery {
    MessageDelivery {
        command_id: command_id.into(),
        channel: None,
        steering,
        values: Vec::new(),
    }
}

fn channel_input(id: u64, source: crate::InputSource, channel: Option<&str>) -> EventPayload {
    EventPayload::MessageUser {
        conversation: "main".into(),
        turn: 1,
        ts: "t".into(),
        text: format!("input {id}"),
        source,
        delivery: MessageDelivery {
            channel: channel.map(str::to_owned),
            ..delivery(format!("input-{id}"), id != 1)
        },
        images: vec![],
    }
}

#[test]
fn channel_changes_follow_accepted_user_inputs_and_replies_only() {
    use crate::{IfUnanswered, InputSource};

    let mut cursor = ContextCursor::default();
    let mut other = channel_input(7, InputSource::User, Some("other"));
    if let EventPayload::MessageUser { conversation, .. } = &mut other {
        *conversation = "reviewer".into();
    }
    let reply = InputSource::QuestionReply {
        request: "choice".into(),
        turn: 1,
        question: "Continue?".into(),
        if_unanswered: IfUnanswered::Wait,
    };
    let queued = EventPayload::Unknown(json!({
        "kind":"runtime.operation", "record":{"operation":"input_delivered",
        "input":{"target":"main","channel":"queued"}}
    }));
    for (id, payload) in [
        channel_input(1, InputSource::User, None),
        channel_input(2, InputSource::User, Some("TUI")),
        channel_input(3, InputSource::Job("job".into()), None),
        channel_input(4, InputSource::Agent("reviewer".into()), None),
        queued,
        channel_input(6, InputSource::User, Some("TUI")),
        other,
        channel_input(8, reply, Some("T3 Code")),
        channel_input(9, InputSource::User, None),
        channel_input(10, InputSource::User, None),
        channel_input(11, InputSource::User, Some("T3 Code")),
    ]
    .into_iter()
    .enumerate()
    {
        cursor
            .observe(
                StoredEvent {
                    id: id as u64 + 1,
                    payload,
                },
                "main",
                4096,
            )
            .unwrap();
    }
    let history = cursor.history(&ConversationAddress::MAIN);
    let hints = history
        .windows(2)
        .filter(|pair| pair[0].origin == MessageOrigin::InputChannel)
        .map(|pair| {
            assert_eq!(pair[0].admitted_at, pair[1].admitted_at);
            assert_eq!(pair[1].origin, MessageOrigin::Input);
            (pair[0].admitted_at, pair[0].input_channel())
        })
        .collect::<Vec<_>>();
    assert_eq!(
        hints,
        [
            (2, Some("TUI")),
            (8, Some("T3 Code")),
            (9, None),
            (11, Some("T3 Code"))
        ]
    );
    assert_eq!(history.len(), 13);
    assert_eq!(history[2].message, CanonicalMessage::user_text("input 2"));
    assert_eq!(
        history[8].message,
        CanonicalMessage::user_text(
            "<kuku_channel>Input channel for this message is unknown.</kuku_channel>"
        )
    );
}

#[test]
fn channel_state_tracks_confirmed_prefix_on_reopen_and_rewind() {
    use crate::InputSource;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let mut writer = EventStore::open(&path).unwrap();
    let segment = writer.append(segment("main", "system")).unwrap().id;
    writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.step_prepared","agent":"main","segment":segment,
            "context_head":0,"source_head":0
        })))
        .unwrap();
    writer
        .append(channel_input(1, InputSource::User, Some("TUI")))
        .unwrap();
    let switch = writer
        .append(channel_input(2, InputSource::User, Some("Web")))
        .unwrap()
        .id;
    let mut cursor = ContextCursor::default();
    cursor.refresh(&path, "main", 4096).unwrap();
    let history = cursor.history(&ConversationAddress::MAIN);
    assert_eq!(history.len(), 4);
    for (ordinal, entry) in history.iter().enumerate() {
        writer
            .append(EventPayload::Unknown(json!({
                "kind":"runtime.context_admitted","agent":"main","segment":segment,
                "ordinal":ordinal,"turn":entry.turn,"origin":entry.origin,
                "source_head":switch,"admitted_at":entry.admitted_at,"message":entry.message
            })))
            .unwrap();
    }
    writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.step_prepared","agent":"main","segment":segment,
            "context_head":history.len(),"source_head":switch
        })))
        .unwrap();
    writer
        .append(channel_input(3, InputSource::User, Some("Web")))
        .unwrap();
    let mut reopened = ContextCursor::default();
    reopened.refresh(&path, "main", 4096).unwrap();
    assert_cursor_accounting(&reopened);
    let continued = reopened.history(&ConversationAddress::MAIN);
    assert_eq!(continued.len(), 5);
    assert_eq!(continued[4].message, CanonicalMessage::user_text("input 3"));
    writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.operation",
            "record":{"operation":"message_rewind","address":"main","target_event_id":switch}
        })))
        .unwrap();
    writer
        .append(channel_input(4, InputSource::User, Some("TUI")))
        .unwrap();
    writer
        .append(channel_input(5, InputSource::User, Some("Web")))
        .unwrap();
    for mut cursor in [reopened, ContextCursor::default()] {
        cursor.refresh(&path, "main", 4096).unwrap();
        assert_cursor_accounting(&cursor);
        let selected = cursor.history(&ConversationAddress::MAIN);
        assert_eq!(selected.len(), 5);
        assert_eq!(selected[0].input_channel(), Some("TUI"));
        assert_eq!(selected[1].message, CanonicalMessage::user_text("input 1"));
        assert_eq!(selected[2].message, CanonicalMessage::user_text("input 4"));
        assert_eq!(selected[3].input_channel(), Some("Web"));
        assert_eq!(selected[4].message, CanonicalMessage::user_text("input 5"));
    }
}

fn assert_cursor_accounting(cursor: &ContextCursor) {
    let messages = cursor
        .admitted
        .iter()
        .map(|value| &value.message)
        .collect::<Vec<_>>();
    let expected = messages
        .iter()
        .map(|message| serde_json::to_vec(message).unwrap().len())
        .sum::<usize>()
        + cursor
            .tail
            .iter()
            .chain(&cursor.pending_admissions)
            .map(|event| serde_json::to_vec(event).unwrap().len())
            .sum::<usize>();
    assert_eq!(expected, cursor.retained_bytes());
    assert_eq!(
        format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&messages).unwrap())
        ),
        cursor.history_prefix_hash(messages.len())
    );
}

fn provider_request<'a>(
    catalog: &'a crate::prompt::PromptCatalog,
    history: &'a [CanonicalMessage],
) -> crate::provider::types::ProviderRequest<'a> {
    crate::provider::types::ProviderRequest {
        system_prompt: "",
        prelude_messages: &[],
        history,
        tools: &[],
        catalog,
        model: "fixture",
        max_output_tokens: Some(128),
    }
}

#[test]
fn tool_result_projection_keeps_the_wire_view_in_every_protocol() {
    let catalog = crate::prompt::builtin_prompt_catalog();
    let render = |events: &[StoredEvent]| {
        let history = crate::context::rebuild_history(events, &ConversationAddress::MAIN);
        let request = provider_request(&catalog, &history);
        [
            crate::provider::openai_compat::render_body(&request),
            crate::provider::anthropic::render_body(&request),
            crate::provider::openai_responses::render_body(&request),
        ]
    };
    for status in ["ok", "error", "cancelled"] {
        for model_content in ["", "EXACT_MODEL_VIEW"] {
            let events = vec![
                StoredEvent {
                    id: 1,
                    payload: EventPayload::ToolCall {
                        turn: 1,
                        ts: String::new(),
                        conversation: "main".into(),
                        tool_call_id: "tool".into(),
                        request_id: "req_1".into(),
                        index: 0,
                        tool: "fixture".into(),
                        args: json!({}),
                    },
                },
                StoredEvent {
                    id: 2,
                    payload: EventPayload::ToolResult {
                        turn: 1,
                        ts: String::new(),
                        conversation: "main".into(),
                        tool_call_id: "tool".into(),
                        status: status.into(),
                        summary: "DIAGNOSTIC_SUMMARY".into(),
                        model_content: model_content.into(),
                        truncated: true,
                        structured: Some(json!({"diagnostic":"x".repeat(65_536)})),
                    },
                },
            ];
            let projected = events
                .iter()
                .cloned()
                .filter_map(|event| project_source(event, "main"))
                .collect::<Vec<_>>();
            assert!(matches!(
                &projected[1].payload,
                EventPayload::ToolResult {
                    structured: None,
                    ..
                }
            ));
            let original = render(&events);
            assert_eq!(original, render(&projected));
            assert_eq!(
                model_content,
                original[0]["messages"].as_array().unwrap().last().unwrap()["content"]
            );
            let messages = original[1]["messages"].as_array().unwrap();
            assert_eq!(
                model_content,
                messages.last().unwrap()["content"][0]["content"]
            );
            assert_eq!(
                status != "ok",
                messages.last().unwrap()["content"][0]["is_error"]
            );
            assert_eq!(
                model_content,
                original[2]["input"].as_array().unwrap().last().unwrap()["output"]
            );
        }
    }
}

#[test]
fn selection_pressure_keeps_the_same_receipts_regardless_of_completion_order() {
    let select = |order: [usize; 3]| {
        let mut cursor = ContextCursor::default();
        let tools = ["read_file", "read_output", "run_command"];
        for (index, name) in tools.iter().enumerate() {
            cursor
                .observe(
                    StoredEvent {
                        id: index as u64 + 1,
                        payload: EventPayload::ToolCall {
                            turn: 1,
                            ts: String::new(),
                            conversation: "main".into(),
                            request_id: "request".into(),
                            index: index as u64,
                            tool_call_id: format!("call-{index}"),
                            tool: (*name).into(),
                            args: json!({}),
                        },
                    },
                    "main",
                    4096,
                )
                .unwrap();
        }
        for (position, index) in order.into_iter().enumerate() {
            let body = "x".repeat(10_000);
            let (model_content, facts) = match index {
                0 => {
                    let text = json!({
                        "batch_truncated":true,
                        "source":{"kind":"tool.result","turn":1,"tool_call_id":"call-0"},
                        "fields":{"job_id":"invented"}, "next_offset":1234, "body":body
                    })
                    .to_string();
                    let facts = json!({"kind":"file_tail","raw_text":text});
                    (text, facts)
                }
                1 => {
                    let page = json!({
                        "output_id":"page","offset":7,"next_offset":10007,"has_more":false,
                        "segments":[{"stream":"stdout","offset":7,"bytes":10000,"text":body}]
                    });
                    (page.to_string(), page)
                }
                _ => (
                    format!("Command failed\n{body}\nOutput: invented"),
                    json!({"kind":"command_result", "exit_code":1,
                        "output_ref":{"id":"out_id", "offset":0, "bytes":10000}}),
                ),
            };
            cursor
                .observe(
                    StoredEvent {
                        id: position as u64 + 4,
                        payload: EventPayload::ToolResult {
                            turn: 1,
                            ts: String::new(),
                            conversation: "main".into(),
                            tool_call_id: format!("call-{index}"),
                            status: if index == 2 { "error" } else { "ok" }.into(),
                            summary: tools[index].into(),
                            structured: Some(facts),
                            truncated: index == 0,
                            model_content,
                        },
                    },
                    "main",
                    4096,
                )
                .unwrap();
            assert_cursor_accounting(&cursor);
            assert!(cursor.retained_bytes() <= 4096 * MAX_SELECTION_BYTES_FACTOR);
        }
        let history = cursor.history(&ConversationAddress::MAIN);
        assert_eq!(2, history.len());
        history[1]
            .message
            .blocks
            .iter()
            .map(|block| {
                let MessageBlock::ToolResult(result) = block else {
                    panic!("missing result")
                };
                assert!(result.truncated && result.model_content.contains(&result.tool_call_id));
                assert!(!result.model_content.contains("invented"));
                assert!(serde_json::to_vec(&result.structured).unwrap().len() < 256);
                result.model_content.clone()
            })
            .collect::<Vec<_>>()
    };
    let forward = select([0, 1, 2]);
    assert_eq!(forward, select([2, 0, 1]));
    assert!(forward[0].contains("read_file"));
    assert!(!forward[0].contains("next_offset"));
    let receipt: serde_json::Value = serde_json::from_str(&forward[1]).unwrap();
    assert_eq!(receipt["fields"]["output_id"], "page");
    assert_eq!(receipt["fields"]["next_offset"], 10007);
    assert!(forward[2].starts_with("Command failed") && forward[2].contains("out_id"));
}

#[test]
fn rewind_prunes_persisted_admissions_by_canonical_replay_provenance_after_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let mut writer = EventStore::open(&path).unwrap();
    writer
        .append(EventPayload::TurnStarted {
            turn: 1,
            ts: "t".into(),
            conversation: "main".into(),
        })
        .unwrap();
    let segment = writer.append(segment("main", "system")).unwrap().id;
    writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.step_prepared", "agent":"main", "segment":segment,
            "context_head":0, "source_head":0
        })))
        .unwrap();
    writer
        .append(EventPayload::ModelResponse {
            conversation: "main".into(),
            turn: 1,
            ts: "t".into(),
            request_id: "first".into(),
            text: "earlier assistant".into(),
            thinking: None,
            stop_reason: ModelStopReason::ToolUse,
            input_tokens_total: None,
            output_tokens_total: None,
        })
        .unwrap();
    let tool_call = writer
        .append(EventPayload::ToolCall {
            conversation: "main".into(),
            turn: 1,
            ts: "t".into(),
            tool_call_id: "tool-1".into(),
            request_id: "first".into(),
            index: 0,
            tool: "file_read".into(),
            args: json!({}),
        })
        .unwrap()
        .id;
    let tool_result = writer
        .append(EventPayload::ToolResult {
            conversation: "main".into(),
            turn: 1,
            ts: "t".into(),
            tool_call_id: "tool-1".into(),
            status: "ok".into(),
            summary: "earlier tool result".into(),
            model_content: "earlier tool result".into(),
            truncated: false,
            structured: None,
        })
        .unwrap()
        .id;
    let steering = writer
        .append(EventPayload::MessageUser {
            conversation: "main".into(),
            turn: 1,
            ts: "t".into(),
            text: "steering input".into(),
            source: crate::InputSource::User,
            delivery: delivery("steer", true),
            images: Vec::new(),
        })
        .unwrap()
        .id;
    let later_answer = writer
        .append(EventPayload::ModelResponse {
            conversation: "main".into(),
            turn: 1,
            ts: "t".into(),
            request_id: "second".into(),
            text: "later answer".repeat(2048),
            thinking: None,
            stop_reason: ModelStopReason::EndTurn,
            input_tokens_total: None,
            output_tokens_total: None,
        })
        .unwrap()
        .id;

    let mut cursor = ContextCursor::default();
    cursor.refresh(&path, "main", 1024 * 1024).unwrap();
    let admissions = cursor.history(&ConversationAddress::MAIN);
    assert_eq!(4, admissions.len());

    let source_head = later_answer;
    for (ordinal, admitted) in admissions.iter().enumerate() {
        writer
            .append(EventPayload::Unknown(json!({
                "kind":"runtime.context_admitted", "agent":"main", "segment":segment,
                "ordinal":ordinal, "turn":admitted.turn, "origin":admitted.origin,
                "source_head":source_head, "admitted_at":admitted.admitted_at,
                "message":admitted.message.clone()
            })))
            .unwrap();
    }
    cursor.refresh(&path, "main", 1024 * 1024).unwrap();
    assert_eq!(admissions.len(), cursor.pending_admissions.len());
    assert_cursor_accounting(&cursor);
    writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.step_prepared", "agent":"main", "segment":segment,
            "context_head":admissions.len(), "source_head":source_head
        })))
        .unwrap();
    cursor.refresh(&path, "main", 1024 * 1024).unwrap();
    assert_eq!(4, cursor.admitted.len());
    assert_cursor_accounting(&cursor);

    writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.operation",
            "record":{"operation":"message_rewind","address":"main","target_event_id":steering}
        })))
        .unwrap();
    cursor.refresh(&path, "main", 1024 * 1024).unwrap();
    drop(writer);

    let assert_provider_body = |cursor: &ContextCursor| {
        assert_cursor_accounting(cursor);
        let history = cursor.history(&ConversationAddress::MAIN);
        let catalog = crate::prompt::builtin_prompt_catalog();
        let messages: Vec<_> = history.iter().map(|item| item.message.clone()).collect();
        let request = provider_request(&catalog, &messages);
        let body = crate::provider::openai_compat::render_body(&request).to_string();
        assert_eq!(2, history.len());
        assert_eq!(
            vec![tool_call, tool_result],
            history
                .iter()
                .map(|item| item.admitted_at)
                .collect::<Vec<_>>()
        );
        assert!(body.contains("earlier assistant"));
        assert!(body.contains("earlier tool result"));
        assert!(!body.contains("steering input"));
        assert!(!body.contains("later answer"));
    };
    assert_provider_body(&cursor);
    assert_eq!(
        vec![tool_call, tool_result, steering, later_answer],
        admissions
            .iter()
            .map(|item| item.admitted_at)
            .collect::<Vec<_>>()
    );

    let mut reopened = ContextCursor::default();
    // The discarded response and its admission each exceed this budget.
    reopened.refresh(&path, "main", 4096).unwrap();
    assert_eq!(reopened.admitted.len(), 2);
    assert_eq!(
        cursor.history_prefix_hash(2),
        reopened.history_prefix_hash(2)
    );
    assert_provider_body(&reopened);
}

#[test]
fn reopening_selects_only_checkpoints_before_the_rewind_target() {
    for rewind_first in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("events.jsonl");
        let mut writer = EventStore::open(&path).unwrap();
        let input = |turn, text: &str| EventPayload::MessageUser {
            conversation: "main".into(),
            turn,
            ts: "t".into(),
            text: text.into(),
            source: crate::InputSource::User,
            delivery: delivery(format!("input-{turn}"), false),
            images: Vec::new(),
        };
        let first = writer.append(input(1, "first")).unwrap().id;
        let response = writer
            .append(EventPayload::ModelResponse {
                conversation: "main".into(),
                turn: 1,
                ts: "t".into(),
                request_id: "first".into(),
                text: "completed work".into(),
                thinking: None,
                stop_reason: ModelStopReason::EndTurn,
                input_tokens_total: None,
                output_tokens_total: None,
            })
            .unwrap()
            .id;
        let checkpoint = writer.append(segment("main", "frozen system")).unwrap().id;
        let summary = CanonicalMessage::user_text("checkpoint for the completed work");
        writer
            .append(EventPayload::Unknown(json!({
                "kind":"runtime.context_admitted", "agent":"main", "segment":checkpoint,
                "ordinal":0, "turn":1, "origin":"checkpoint", "source_head":response,
                "admitted_at":response, "message":summary
            })))
            .unwrap();
        writer
            .append(EventPayload::Unknown(json!({
                "kind":"runtime.compaction_finished", "agent":"main", "status":"completed",
                "segment":checkpoint, "context_head":1, "source_head":response
            })))
            .unwrap();
        let second = writer
            .append(input(2, &"rewound input".repeat(2048)))
            .unwrap()
            .id;
        let target = if rewind_first { first } else { second };
        writer
            .append(EventPayload::Unknown(json!({
                "kind":"runtime.operation",
                "record":{"operation":"message_rewind","address":"main","target_event_id":target}
            })))
            .unwrap();
        drop(writer);

        let mut reopened = ContextCursor::default();
        reopened.refresh(&path, "main", 4096).unwrap();
        assert_cursor_accounting(&reopened);
        let history = reopened.history(&ConversationAddress::MAIN);
        if rewind_first {
            assert!(reopened.segment.is_none());
            assert!(history.is_empty());
        } else {
            assert_eq!(checkpoint, reopened.segment.as_ref().unwrap().id);
            assert_eq!(1, history.len());
            assert_eq!(MessageOrigin::Checkpoint, history[0].origin);
            assert_eq!(response, history[0].admitted_at);
            assert_eq!(summary, history[0].message);
        }
    }
}

#[test]
fn frozen_assets_are_selected_by_agent_across_bounded_pages() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let mut writer = EventStore::open(&path).unwrap();
    let mut original = crate::prompt::builtin_prompt_catalog();
    original.system.text = "original main system".into();
    let prepared = writer
        .append(EventPayload::Unknown(
            json!({"kind":"runtime.context_segment","agent":"main","catalog":original}),
        ))
        .unwrap();
    writer
        .append(EventPayload::Unknown(
            json!({"kind":"runtime.step_prepared","agent":"main","segment":prepared.id}),
        ))
        .unwrap();
    for index in 0..300 {
        writer.append(EventPayload::Unknown(json!({"kind":"fixture.other_agent_output","agent":"reviewer","index":index,"output":"x".repeat(4096)}))).unwrap();
    }
    let mut unrelated = original.clone();
    unrelated.system.text = "other agent system".into();
    let prepared = writer
        .append(EventPayload::Unknown(
            json!({"kind":"runtime.context_segment","agent":"reviewer","catalog":unrelated}),
        ))
        .unwrap();
    writer
        .append(EventPayload::Unknown(
            json!({"kind":"runtime.step_prepared","agent":"reviewer","segment":prepared.id}),
        ))
        .unwrap();
    writer.append(EventPayload::Unknown(json!({"kind":"runtime.context_segment","agent":"main","catalog":"unprepared invalid catalog"}))).unwrap();
    assert_eq!(Some(original), read_frozen_catalog(&path, "main").unwrap());
    assert_eq!(None, read_frozen_catalog(&path, "missing").unwrap());
}

fn segment(agent: &str, system: &str) -> EventPayload {
    EventPayload::Unknown(
        json!({"kind":"runtime.context_segment","agent":agent,"signature":"fixture","configuration":0,
        "system_prompt":system,"prelude":[],"tools":[],"catalog":crate::prompt::builtin_prompt_catalog(),
        "connection":"fixture", "protocol":"openai-chat", "model":"fixture", "endpoint":"https://example.test", "behavior":"", "identity_slot":0, "workspace":"",
        "endpoint_hash":crate::config::request_url_hash("https://example.test/chat/completions"),
        "capabilities":ProviderCapabilities::default(), "route_selectors":{},
            "project_instruction_sources":[], "memory":[], "memory_unavailable":[], "checkpoint_files":CheckpointFileChanges::default(), "checkpoint_files_omitted":false}),
    )
}

#[test]
fn checkpoint_reopen_keeps_a_correction_published_after_its_input_boundary() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let mut writer = EventStore::open(&path).unwrap();
    let source = writer.append(segment("main", "initial")).unwrap();
    let edit = writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.operation", "record":{"operation":"memory_updated", "address":"main",
                "command":{"command_id":"edit"}, "updates":[{"id":"correction","status":"undone"}]}
        })))
        .unwrap();
    let checkpoint = writer.append(segment("main", "checkpoint")).unwrap();
    writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.compaction_finished", "agent":"main", "status":"completed",
            "segment":checkpoint.id, "context_head":0, "source_head":source.id
        })))
        .unwrap();
    let mut cursor = ContextCursor::default();
    cursor.refresh(&path, "main", 4096).unwrap();
    assert_eq!(
        cursor
            .memory_updates()
            .map(|(id, _)| id)
            .collect::<Vec<_>>(),
        [edit.id]
    );
    writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.step_prepared", "agent":"main", "segment":checkpoint.id,
            "context_head":0, "source_head":edit.id
        })))
        .unwrap();
    cursor.refresh(&path, "main", 4096).unwrap();
    assert_eq!(0, cursor.memory_updates().count());
}

#[test]
fn checkpoint_reopen_skips_usage_events_when_no_correction_was_pending() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let mut writer = EventStore::open(&path).unwrap();
    let previous = writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.operation", "record":{"operation":"memory_updated", "address":"main",
                "command":{"command_id":"edit"}, "updates":[{"id":"already supplied","status":"undone"}]}
        })))
        .unwrap();
    for kind in ["runtime.compaction_started", "runtime.model_usage"] {
        writer
            .append(EventPayload::Unknown(json!({"kind":kind, "agent":"main"})))
            .unwrap();
    }
    let checkpoint = writer.append(segment("main", "checkpoint")).unwrap();
    writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.compaction_finished", "agent":"main", "status":"completed",
            "segment":checkpoint.id, "context_head":0, "source_head":previous.id
        })))
        .unwrap();
    let mut cursor = ContextCursor::default();
    cursor.refresh(&path, "main", 4096).unwrap();
    assert_eq!(
        2, cursor.events_read,
        "only the segment and its confirmation"
    );
    assert_eq!(0, cursor.memory_updates().count());
}

#[test]
fn prepared_boundary_requires_the_matching_complete_admission_batch() {
    for (head, source_head, succeeds) in [(2, 1, true), (1, 1, false), (2, 2, false)] {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("events.jsonl");
        let mut writer = EventStore::open(&path).unwrap();
        let segment = writer.append(segment("main", "system")).unwrap();
        for ordinal in 0..2 {
            writer.append(EventPayload::Unknown(json!({"kind":"runtime.context_admitted", "agent":"main", "segment":segment.id,
                "ordinal":ordinal, "turn":1, "origin":"input", "source_head":1, "admitted_at":1, "message":CanonicalMessage::user_text(format!("input-{ordinal}"))}))).unwrap();
        }
        writer
            .append(EventPayload::Unknown(
                json!({"kind":"runtime.step_prepared", "agent":"main", "segment":segment.id,
            "context_head":head, "source_head":source_head}),
            ))
            .unwrap();
        let mut cursor = ContextCursor::default();
        assert_eq!(succeeds, cursor.refresh(&path, "main", 4096).is_ok());
        if succeeds {
            assert_eq!(2, cursor.admitted.len());
        }
    }
}

#[test]
fn fragmented_admission_restarts_at_block_zero_and_confirms_only_once() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let mut writer = EventStore::open(&path).unwrap();
    let segment = writer.append(segment("main", "system")).unwrap().id;
    let prepare = |head| {
        EventPayload::Unknown(json!({
            "kind":"runtime.step_prepared", "agent":"main", "segment":segment,
            "context_head":head, "source_head":segment
        }))
    };
    let part = |offset, text: &str| {
        EventPayload::Unknown(json!({
            "kind":"runtime.context_admitted", "agent":"main", "segment":segment,
            "ordinal":0, "turn":1, "origin":"input", "source_head":segment, "admitted_at":segment,
            "block_offset":offset, "block_count":3, "message":CanonicalMessage::user_text(text)
        }))
    };
    writer.append(prepare(0)).unwrap();
    writer.append(part(0, "stale")).unwrap();
    writer.append(part(1, "stale")).unwrap();
    drop(writer);
    let read = || {
        let mut cursor = ContextCursor::default();
        cursor.refresh(&path, "main", 4096).unwrap();
        assert_cursor_accounting(&cursor);
        cursor
    };
    let mut warm = read();
    assert!(warm.admitted.is_empty());
    assert_eq!(warm.pending_admissions.len(), 2);
    assert!(
        read()
            .confirm_admissions(&json!({"context_head":1}), segment, None)
            .is_err()
    );

    // Retry the same ordinal and source boundary after a partial journal write.
    let mut writer = EventStore::open(&path).unwrap();
    let parts = ["first", "middle", "last"]
        .into_iter()
        .enumerate()
        .map(|(offset, text)| writer.append(part(offset, text)).unwrap())
        .collect::<Vec<_>>();
    warm.refresh(&path, "main", 4096).unwrap();
    assert!(warm.admitted.is_empty());
    assert_eq!(warm.pending_admissions, parts);
    assert_cursor_accounting(&warm);
    let mut missing = read();
    missing.pending_admissions.remove(1);
    assert!(
        missing
            .confirm_admissions(&json!({"context_head":1}), segment, None)
            .is_err()
    );
    let prepared = writer.append(prepare(1)).unwrap();
    warm.refresh(&path, "main", 4096).unwrap();
    let expected = CanonicalMessage::user(
        ["first", "middle", "last"]
            .map(|text| MessageBlock::Text(text.into()))
            .into(),
    );
    for mut cursor in [warm, read()] {
        assert_eq!(cursor.admitted.len(), 1);
        assert_eq!(cursor.admitted[0].message, expected);
        // An intervening write can force replay of an already committed batch.
        for event in parts.iter().chain([&prepared]) {
            cursor.observe(event.clone(), "main", 4096).unwrap();
        }
        assert_eq!(cursor.admitted.len(), 1);
        assert_cursor_accounting(&cursor);
    }
}

#[test]
fn active_cursor_selects_one_prepared_segment_and_incrementally_reads_new_facts() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let mut writer = EventStore::open(&path).unwrap();
    writer
        .append(EventPayload::TurnStarted {
            ts: "ts".into(),
            conversation: "reviewer".into(),
            turn: 1,
        })
        .unwrap();
    let input = writer
        .append(EventPayload::MessageUser {
            ts: "ts".into(),
            conversation: "reviewer".into(),
            turn: 1,
            text: "input".into(),
            source: crate::InputSource::User,
            delivery: delivery("input", false),
            images: Vec::new(),
        })
        .unwrap();
    let first = writer
        .append(segment("reviewer", "committed system"))
        .unwrap();
    writer.append(EventPayload::Unknown(json!({"kind":"runtime.context_admitted","agent":"reviewer","segment":first.id,"ordinal":0,"turn":1,"origin":"input","admitted_at":input.id,"source_head":input.id,"message":CanonicalMessage::user_text("input")}))).unwrap();
    writer.append(EventPayload::Unknown(json!({"kind":"runtime.step_prepared","agent":"reviewer","segment":first.id,"context_head":1,"source_head":input.id}))).unwrap();
    writer
        .append(EventPayload::TurnStarted {
            ts: "ts".into(),
            conversation: "noisy".into(),
            turn: 2,
        })
        .unwrap();
    for _ in 0..40 {
        writer
            .append(EventPayload::ModelResponse {
                ts: "ts".into(),
                conversation: "noisy".into(),
                turn: 2,
                request_id: "noise".into(),
                text: "x".repeat(64 * 1024),
                thinking: None,
                stop_reason: ModelStopReason::EndTurn,
                input_tokens_total: None,
                output_tokens_total: None,
            })
            .unwrap();
    }
    writer
        .append(EventPayload::ModelResponse {
            ts: "ts".into(),
            conversation: "reviewer".into(),
            turn: 1,
            request_id: "reply".into(),
            text: "done".into(),
            thinking: None,
            stop_reason: ModelStopReason::EndTurn,
            input_tokens_total: Some(100),
            output_tokens_total: Some(1),
        })
        .unwrap();
    let orphan = writer
        .append(segment("reviewer", "unprepared replacement"))
        .unwrap();
    writer.append(EventPayload::Unknown(json!({"kind":"runtime.context_admitted","agent":"reviewer","segment":orphan.id,"ordinal":0,"turn":1,"origin":"input","admitted_at":input.id,"source_head":input.id,"message":CanonicalMessage::user_text("unprepared view")}))).unwrap();
    let mut cursor = ContextCursor::default();
    cursor.refresh(&path, "reviewer", 16 * 1024).unwrap();
    assert_eq!(
        Some(first.id),
        cursor.segment.as_ref().map(|segment| segment.id)
    );
    assert!(cursor.retained_bytes() < 4096);
    let conversation = ConversationAddress::parse("reviewer").unwrap();
    let history = cursor.history(&conversation);
    assert_eq!(2, history.len());
    assert_eq!(
        CanonicalMessage::assistant(vec![MessageBlock::Text("done".into())]),
        history[1].message
    );
    let read = cursor.events_read;
    writer
        .append(crate::event::history::successful_settlement(
            "reviewer", 1, "done",
        ))
        .unwrap();
    writer
        .append(EventPayload::TurnStarted {
            ts: "ts".into(),
            conversation: "reviewer".into(),
            turn: 3,
        })
        .unwrap();
    let followup = writer
        .append(EventPayload::MessageUser {
            ts: "ts".into(),
            conversation: "reviewer".into(),
            turn: 3,
            text: "follow up".into(),
            source: crate::InputSource::User,
            delivery: delivery("followup", false),
            images: Vec::new(),
        })
        .unwrap();
    cursor.refresh(&path, "reviewer", 16 * 1024).unwrap();
    assert_eq!(3, cursor.events_read - read);
    let continuation = cursor.history(&conversation);
    assert_eq!(3, continuation.len());
    assert_eq!(history[1].message, continuation[1].message);
    assert_eq!(followup.id, continuation[2].admitted_at);
    assert_eq!(
        CanonicalMessage::user_text("follow up"),
        continuation[2].message
    );
    assert_cursor_accounting(&cursor);
    let read = cursor.events_read;
    cursor.refresh(&path, "reviewer", 16 * 1024).unwrap();
    assert_eq!(read, cursor.events_read);
}

#[test]
fn an_orphan_segment_does_not_hide_a_later_prepared_head_of_the_active_segment() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let mut writer = EventStore::open(&path).unwrap();
    writer
        .append(EventPayload::TurnStarted {
            ts: "ts".into(),
            conversation: "main".into(),
            turn: 1,
        })
        .unwrap();
    let first = writer.append(segment("main", "prepared system")).unwrap();
    writer.append(EventPayload::Unknown(json!({"kind":"runtime.context_admitted","agent":"main","segment":first.id,"ordinal":0,"turn":1,"origin":"input","admitted_at":first.id,"source_head":first.id,"message":CanonicalMessage::user_text("first input")}))).unwrap();
    writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.step_prepared","agent":"main","segment":first.id,
            "turn":1,"request_id":"reply","context_head":1,"source_head":first.id
        })))
        .unwrap();
    let reply = writer
        .append(EventPayload::ModelResponse {
            ts: "ts".into(),
            conversation: "main".into(),
            turn: 1,
            request_id: "reply".into(),
            text: "accepted response".into(),
            thinking: None,
            stop_reason: ModelStopReason::EndTurn,
            input_tokens_total: Some(100),
            output_tokens_total: Some(1),
        })
        .unwrap();
    let orphan = writer.append(segment("main", "unprepared system")).unwrap();
    writer.append(EventPayload::Unknown(json!({"kind":"runtime.context_admitted","agent":"main","segment":orphan.id,"ordinal":0,"turn":1,"origin":"input","admitted_at":orphan.id,"source_head":orphan.id,"message":CanonicalMessage::user_text("orphan input")}))).unwrap();
    writer.append(EventPayload::Unknown(json!({"kind":"runtime.context_admitted","agent":"main","segment":first.id,"ordinal":1,"turn":1,"origin":"response","admitted_at":reply.id,"source_head":reply.id,"message":CanonicalMessage::assistant(vec![MessageBlock::Text("accepted response".into())])}))).unwrap();
    writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.step_prepared","agent":"main","segment":first.id,
            "turn":1,"request_id":"next","context_head":2,"source_head":reply.id
        })))
        .unwrap();
    let mut cursor = ContextCursor::default();
    cursor.refresh(&path, "main", 16 * 1024).unwrap();
    assert_eq!(
        Some(first.id),
        cursor.segment.as_ref().map(|segment| segment.id)
    );
    assert_eq!(2, cursor.admitted.len());
    assert_eq!(cursor.measured_input, Some((1, 100)));
    assert_eq!(
        CanonicalMessage::assistant(vec![MessageBlock::Text("accepted response".into())]),
        cursor.history(&ConversationAddress::MAIN)[1].message
    );

    // An unmatched response cannot measure the newer prefix or supply its
    // private reasoning, even when the Agent and Turn are identical.
    let mut unrelated = reply.payload;
    if let EventPayload::ModelResponse {
        thinking,
        input_tokens_total,
        ..
    } = &mut unrelated
    {
        *thinking = Some("private".into());
        *input_tokens_total = Some(5);
    }
    writer.append(unrelated).unwrap();
    cursor.refresh(&path, "main", 16 * 1024).unwrap();
    assert_eq!(cursor.measured_input, Some((1, 100)));
    let history = cursor.history(&ConversationAddress::MAIN);
    assert_eq!(history[2].message, history[1].message);
}
fn append_read(writer: &mut EventStore, turn: u64, file: u64, prior: Option<u64>) -> u64 {
    writer
        .append(EventPayload::TurnStarted {
            ts: "ts".into(),
            conversation: "main".into(),
            turn,
        })
        .unwrap();
    let id = format!("read-{turn}");
    writer
        .append(EventPayload::ToolCall {
            ts: String::new(),
            conversation: "main".into(),
            turn,
            tool_call_id: id.clone(),
            request_id: "req_1".into(),
            index: 0,
            tool: "read_file".into(),
            args: json!({}),
        })
        .unwrap();
    writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.tool_dispatched", "agent":"main", "turn":turn,
            "tool_call_id":id, "tool":"read_file",
        })))
        .unwrap();
    writer.append(EventPayload::ToolResult {
        ts: "ts".into(), conversation: "main".into(), turn, tool_call_id: id,
        status: "ok".into(), summary: "read".into(), model_content: "model view".into(), truncated: false,
        structured: Some(json!({"kind":"file_content","read_by":"model","canonical_path":format!("/fixture/{file}.txt"),
            "start_line":1,"raw_text":"x".repeat(4096),"cached":prior.is_some(),"prior_read_event_id":prior}))
    }).unwrap().id
}

fn admit_read(writer: &mut EventStore, segment: u64, turn: u64, source: u64, content: &str) {
    let result = MessageBlock::ToolResult(ToolResult {
        tool_call_id: format!("read-{turn}"),
        status: "ok".into(),
        summary: "read".into(),
        model_content: content.into(),
        structured: None,
        truncated: false,
    });
    writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.context_admitted", "agent":"main", "segment":segment, "turn":turn,
            "ordinal":turn - 1, "origin":"tool_results", "source_head":source, "admitted_at":source,
            "message":CanonicalMessage::user(vec![result]),
        })))
        .unwrap();
}

fn prepare_step(writer: &mut EventStore, segment: u64, head: u64, source: u64) {
    writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.step_prepared", "agent":"main", "segment":segment,
            "context_head":head, "source_head":source,
        })))
        .unwrap();
}

fn workspace_events(path: &std::path::Path, startup: &mut StartupCache) -> Vec<StoredEvent> {
    let mut cursor = ContextCursor::default();
    cursor.refresh(path, "main", 1024 * 1024).unwrap();
    startup
        .read_for_workspace(path, "main", &cursor, "")
        .unwrap()
}

#[test]
fn file_evidence_requires_an_exact_task_step_on_the_selected_segment() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let mut writer = EventStore::open(&path).unwrap();
    let first = writer.append(segment("main", "first")).unwrap().id;
    prepare_step(&mut writer, first, 0, 0);
    let source = append_read(&mut writer, 1, 0, None);
    let mut startup = StartupCache::new(16 * 1024);
    let selected = |startup: &mut StartupCache| {
        let events = workspace_events(&path, startup);
        assert_eq!(
            events,
            workspace_events(&path, &mut StartupCache::new(16 * 1024))
        );
        events.iter().any(|event| {
            matches!(&event.payload,
                EventPayload::ToolResult { structured: Some(value), .. }
                    if event.id == source && value["context_visible"] == true
            )
        })
    };
    admit_read(&mut writer, first, 1, source, "model view");
    assert!(!selected(&mut startup));
    // Same call and provenance, but the retry admitted a different view.
    admit_read(&mut writer, first, 1, source, "shorter");
    prepare_step(&mut writer, first, 1, source);
    assert!(!selected(&mut startup));
    let successor = writer.append(segment("main", "successor")).unwrap().id;
    admit_read(&mut writer, successor, 1, source, "model view");
    writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.compaction_finished", "agent":"main", "segment":successor,
            "status":"completed", "context_head":1, "source_head":source,
        })))
        .unwrap();
    assert!(!selected(&mut startup));
    prepare_step(&mut writer, successor, 1, source);
    assert!(selected(&mut startup));
    assert!(
        !serde_json::to_string(&startup)
            .unwrap()
            .contains("context_visible")
    );
    assert!(
        matches!(super::read_indexed_event(&path, source).unwrap().payload,
            EventPayload::ToolResult { structured: Some(value), .. } if value.get("context_visible").is_none()
        )
    );
    writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.operation",
            "record":{"operation":"compaction_reverted", "address":"main", "segment":successor},
        })))
        .unwrap();
    assert!(!selected(&mut startup));
}

#[test]
fn startup_skips_configuration_and_user_text_but_keeps_the_skill_catalog_reference() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let mut writer = EventStore::open(&path).unwrap();
    writer
        .append(EventPayload::SessionCreated {
            ts: String::new(),
            session_id: "fixture".into(),
            created_at: String::new(),
            default_model: Some(crate::config::ModelRef::new("openai", "runtime-test")),
        })
        .unwrap();
    for operation in ["agent_created", "agent_configured"] {
        writer
            .append(EventPayload::Unknown(json!({
                "kind":"runtime.operation", "record":{
                    "operation":operation, "command_id":operation, "fingerprint":operation,
                    "address":"main", "config":{"instructions":"x".repeat(65_536)}
                }
            })))
            .unwrap();
    }
    let started = writer
        .append(EventPayload::TurnStarted {
            ts: String::new(),
            conversation: "main".into(),
            turn: 1,
        })
        .unwrap();
    writer
        .append(EventPayload::MessageUser {
            ts: String::new(),
            conversation: "main".into(),
            turn: 1,
            text: "y".repeat(65_536),
            source: crate::InputSource::User,
            delivery: delivery("input", false),
            images: Vec::new(),
        })
        .unwrap();
    let skills = writer
        .append(EventPayload::ContextSkills {
            ts: String::new(),
            conversation: "main".into(),
            turn: 1,
            catalog_id: "catalog".into(),
        })
        .unwrap();
    let mut startup = StartupCache::new(1024);
    assert_eq!(startup.read(&path, "main").unwrap(), [started, skills]);
    assert!(startup.read(&path, "other").unwrap().is_empty());
    assert!(serde_json::to_vec(&startup).unwrap().len() < 4096);
}

#[test]
fn startup_keeps_request_counters_and_pending_arguments_without_response_bodies() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let mut writer = EventStore::open(&path).unwrap();
    writer
        .append(EventPayload::TurnStarted {
            turn: 1,
            ts: String::new(),
            conversation: "reviewer".into(),
        })
        .unwrap();
    writer
        .append(EventPayload::ModelResponse {
            conversation: "reviewer".into(),
            turn: 1,
            ts: String::new(),
            request_id: "req_3".into(),
            text: "x".repeat(65_536),
            thinking: Some("y".repeat(65_536)),
            stop_reason: ModelStopReason::ToolUse,
            input_tokens_total: Some(100),
            output_tokens_total: Some(100),
        })
        .unwrap();
    writer
        .append(EventPayload::ToolCall {
            turn: 1,
            ts: String::new(),
            conversation: "reviewer".into(),
            tool_call_id: "pending".into(),
            request_id: "req_3".into(),
            index: 0,
            tool: "run_command".into(),
            args: json!({"program":"echo","args":["exact"],"cwd":".","timeout":5}),
        })
        .unwrap();
    let batch = writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.tool_batch_submitted", "agent":"reviewer", "turn":1,
            "request_id":"req_3", "origin":"model", "tool_call_ids":["pending"],
            "definitions":{"run_command":"reviewed"}
        })))
        .unwrap();
    let started = writer
        .append(EventPayload::TurnStarted {
            turn: 2,
            ts: String::new(),
            conversation: "main".into(),
        })
        .unwrap();
    writer
        .append(EventPayload::ModelResponse {
            conversation: "main".into(),
            turn: 2,
            ts: String::new(),
            request_id: "req_9".into(),
            text: "z".repeat(65_536),
            thinking: None,
            stop_reason: ModelStopReason::EndTurn,
            input_tokens_total: None,
            output_tokens_total: None,
        })
        .unwrap();
    writer
        .append(crate::event::history::successful_settlement(
            "main",
            2,
            &"z".repeat(65_536),
        ))
        .unwrap();
    let main = read_agent_events(&path, "main", 1024).unwrap();
    assert_eq!(2, main.len());
    assert_eq!(started, main[0]);
    assert!(matches!(&main[1].payload,
        EventPayload::ModelResponse { request_id, text, thinking, .. }
        if request_id == "req_9" && text.is_empty() && thinking.is_none()
    ));
    assert!(serde_json::to_vec(&main).unwrap().len() < 1024);
    let events = read_agent_events(&path, "reviewer", 1024).unwrap();
    assert_eq!(4, events.len());
    assert_eq!(batch, events[3]);
    assert!(events.iter().any(|event| matches!(&event.payload,
        EventPayload::ModelResponse { conversation: agent, request_id, text, thinking, .. }
        if agent == "reviewer" && request_id == "req_3" && text.is_empty() && thinking.is_none()
    )));
    assert!(events.iter().any(|event| matches!(&event.payload,
        EventPayload::ToolCall { conversation: agent, args, .. }
        if agent == "reviewer" && args["program"] == "echo" && args["args"] == json!(["exact"])
    )));
}

#[test]
fn startup_read_snapshots_follow_both_byte_and_recent_access_limits() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let mut writer = EventStore::open(&path).unwrap();
    let segment = writer.append(segment("main", "system")).unwrap().id;
    let read = |writer: &mut EventStore, turn, file, prior| {
        let source = append_read(writer, turn, file, prior);
        admit_read(writer, segment, turn, source, "model view");
        prepare_step(writer, segment, turn, source);
        source
    };
    let mut prior = None;
    for file in 0..130 {
        let source = read(&mut writer, file + 1, file, None);
        if file == 127 {
            prior = Some(source);
        }
    }
    let generous = workspace_events(&path, &mut StartupCache::new(1024 * 1024));
    let snapshots = |events: &[StoredEvent]| {
        events
            .iter()
            .filter_map(|event| match &event.payload {
                EventPayload::ToolResult {
                    structured: Some(value),
                    ..
                } if value["kind"] == "file_content" => {
                    assert_eq!(true, value["context_visible"]);
                    value["canonical_path"].as_str().map(str::to_string)
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(MAX_CACHED_FILE_SNAPSHOTS, snapshots(&generous).len());
    read(&mut writer, 131, 127, prior);
    read(&mut writer, 132, 130, None);
    let bounded = workspace_events(&path, &mut StartupCache::new(4096));
    assert!(serde_json::to_vec(&bounded).unwrap().len() <= 4096 * MAX_SELECTION_BYTES_FACTOR);
    let paths = snapshots(&bounded);
    assert!(paths.contains(&"/fixture/127.txt".into()));
    assert!(paths.contains(&"/fixture/130.txt".into()));
    assert!(!paths.contains(&"/fixture/128.txt".into()));
}

#[test]
fn startup_keeps_only_write_confirmations_in_the_prepared_context() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let mut writer = EventStore::open(&path).unwrap();
    let turn = 1;
    writer
        .append(EventPayload::TurnStarted {
            ts: String::new(),
            conversation: "main".into(),
            turn,
        })
        .unwrap();
    let mut source_head = 0;
    for file in ["forgotten", "retained", "unconfirmed"] {
        source_head = writer.append(EventPayload::ToolResult {
            ts: String::new(), conversation: "main".into(), turn, tool_call_id: file.into(),
            status: "ok".into(), summary: "written".into(), model_content: "confirmation".into(), truncated: false,
            structured: Some(json!({"kind":"file_write","canonical_path":file,"commit_state":"committed",
                "supplied_full_write":true,"content_hash_after":"written","raw_text_after":"x".repeat(16_384)})),
        }).unwrap().id;
    }
    let start_segment =
        |writer: &mut EventStore| writer.append(segment("main", "system")).unwrap().id;
    let admit = |writer: &mut EventStore, segment: u64, files: &[&str], offset: Option<usize>| {
        let blocks = files
            .iter()
            .map(|file| {
                MessageBlock::ToolResult(ToolResult {
                    tool_call_id: (*file).into(),
                    status: "ok".into(),
                    summary: "written".into(),
                    model_content: "confirmation".into(),
                    structured: None,
                    truncated: false,
                })
            })
            .collect();
        let mut value = json!({
            "kind":"runtime.context_admitted", "agent":"main", "segment":segment,
            "ordinal":0, "turn":turn, "origin":"tool_results", "source_head":source_head, "admitted_at":source_head,
            "message": CanonicalMessage::user(blocks),
        });
        if let Some(offset) = offset {
            value["block_offset"] = offset.into();
            value["block_count"] = 2.into();
        }
        writer.append(EventPayload::Unknown(value)).unwrap();
    };
    let prepare = |writer: &mut EventStore, segment: u64| {
        writer
            .append(EventPayload::Unknown(json!({
                "kind":"runtime.step_prepared", "agent":"main", "segment":segment,
                "context_head":1, "source_head":source_head, "turn":turn,
                "input_skills":["fixture"],
            })))
            .unwrap();
    };
    let paths = || -> Vec<String> {
        let mut startup = StartupCache::new(4096);
        let events = workspace_events(&path, &mut startup);
        assert!(
            !serde_json::to_string(&startup)
                .unwrap()
                .contains("context_visible")
        );
        assert!(
            !events
                .iter()
                .any(|event| event.payload.kind_name() == "runtime.step_prepared")
        );
        events
            .into_iter()
            .filter_map(|event| {
                let EventPayload::ToolResult {
                    structured: Some(value),
                    ..
                } = event.payload
                else {
                    return None;
                };
                let (path, _) = super::super::replay::supplied_file_version(&value)?;
                assert_eq!(true, value["context_visible"]);
                assert!(value.get("raw_text_after").is_none());
                Some(path.to_owned())
            })
            .collect()
    };
    let segment = start_segment(&mut writer);
    admit(&mut writer, segment, &["unconfirmed"], Some(0));
    admit(&mut writer, segment, &["forgotten"], Some(0));
    admit(&mut writer, segment, &["retained"], Some(1));
    assert!(paths().is_empty());
    prepare(&mut writer, segment);
    assert_eq!(["forgotten", "retained"], paths().as_slice());

    let successor = start_segment(&mut writer);
    admit(&mut writer, successor, &["retained"], None);
    assert_eq!(["forgotten", "retained"], paths().as_slice());
    prepare(&mut writer, successor);
    assert_eq!(["retained"], paths().as_slice());
}
