use kuku::context::{
    CanonicalMessage, ContextInput, EnvironmentSource, InstructionSource, MemorySource,
    MessageBlock, ToolResult, ToolSchema, ToolUse, assemble_context, rebuild_history,
};
use kuku::conversation::address::ConversationAddress;
use kuku::event::{EventPayload, EventStore};
use kuku::prompt::builtin_prompt_catalog;
use serde_json::json;

#[test]
fn rebuilds_and_assembles_context_from_events_and_explicit_sources() {
    let temp = tempfile::tempdir().unwrap();
    let events_path = temp.path().join("events.jsonl");
    let mut store = EventStore::open(&events_path).unwrap();

    store
        .append(EventPayload::MessageUser {
            turn: 1,
            ts: "2026-05-13T00:00:00Z".to_string(),
            conversation: "main".to_string(),
            text: "inspect".to_string(),
            source: kuku::InputSource::User,
            delivery: kuku::event::types::MessageDelivery {
                command_id: "input".into(),
                channel: None,
                steering: false,
                values: Vec::new(),
            },
            images: Vec::new(),
        })
        .unwrap();
    store
        .append(EventPayload::ModelResponse {
            conversation: "main".into(),
            turn: 1,
            ts: "2026-05-13T00:00:01Z".to_string(),
            request_id: "req_1".to_string(),
            text: "Done.".to_string(),
            thinking: None,
            stop_reason: kuku::event::ModelStopReason::EndTurn,
            input_tokens_total: Some(3),
            output_tokens_total: None,
        })
        .unwrap();

    let events = EventStore::replay(&events_path).unwrap();
    let history = rebuild_history(&events, &ConversationAddress::MAIN);
    assert_eq!(
        history,
        vec![
            CanonicalMessage::user_text("inspect"),
            CanonicalMessage::assistant(vec![MessageBlock::Text("Done.".to_string())]),
        ]
    );

    let project_instructions = vec![InstructionSource {
        path: "/workspace/AGENTS.md".to_string(),
        kind: "agents".to_string(),
        hash: "sha256:agents".to_string(),
        content: "instructions".to_string(),
    }];
    let global_memory = MemorySource {
        path: "/home/user/.kuku/memory.md".to_string(),
        hash: "sha256:global".to_string(),
        content: "global".to_string(),
    };
    let project_memory = MemorySource {
        path: "/home/user/.kuku/p/workspace/memory.md".to_string(),
        hash: "sha256:project".to_string(),
        content: "project".to_string(),
    };
    let tools = vec![ToolSchema {
        name: "read".to_string(),
        description: "Read a file".to_string(),
        input_schema: json!({"type": "object"}),
    }];

    let assembly = assemble_context(
        ContextInput {
            environment: EnvironmentSource {
                workspace_path: "/workspace".to_string(),
                platform: "linux".to_string(),
                current_date: "2026-05-14".to_string(),
            },
            project_instructions: project_instructions.clone(),
            global_memory: Some(global_memory.clone()),
            project_memory: Some(project_memory.clone()),
            history: history.clone(),
            tools: tools.clone(),
            models: Vec::new(),
            runtime_blocks: None,
            enable_memory: false,
            agent_instructions: String::new(),
        },
        &builtin_prompt_catalog(),
    )
    .unwrap();

    assert!(assembly.system_prompt.contains("<kuku_foundation>"));
    assert!(
        assembly
            .system_prompt
            .contains("put the content in your reply")
    );
    assert!(!assembly.system_prompt.contains("To change the workspace"));
    assert!(assembly.system_prompt.contains("<kuku_hard_rules>"));
    assert!(assembly.system_prompt.contains("<kuku_shared_style>"));
    assert_eq!(assembly.prelude_messages.len(), 2);
    assert_eq!(assembly.history, history);
    assert_eq!(assembly.tools, tools);
    assert_eq!(assembly.project_instruction_sources, project_instructions);
    assert_eq!(
        assembly.memory_sources,
        vec![global_memory.clone(), project_memory.clone()]
    );
    assert_eq!(assembly.prompt_asset_sources.len(), 3);
    assert!(
        !assembly
            .prompt_asset_sources
            .iter()
            .any(|asset| asset.path.ends_with("blocks/memory.md"))
    );

    match &assembly.prelude_messages[1].blocks[..] {
        [MessageBlock::Text(text)] => {
            assert!(text.contains("<kuku_project_context>"));
            assert!(text.contains("Workspace root: /workspace"));
            assert!(text.contains("Platform: linux"));
            assert!(!text.contains("Current date: 2026-05-14"));
            assert!(text.contains("instructions"));
            assert!(!text.contains("<kuku_current_task>"));
        }
        other => panic!("expected project-policy text block, got {other:?}"),
    }

    match &assembly.prelude_messages[0].blocks[..] {
        [MessageBlock::Text(text)] => {
            assert!(text.contains("<kuku_tool_guidance>"));
            assert!(text.contains(
                "Use tools when the task needs information or an action outside the conversation."
            ));
        }
        other => panic!("expected tool-guidance text block, got {other:?}"),
    }

    let builtin = builtin_prompt_catalog();
    assert_eq!(assembly.prompt_asset_sources[0].hash, builtin.system.hash);
    assert!(assembly.prompt_asset_sources.iter().any(|source| {
        source.path == builtin.blocks["tool-guidance"].path
            && source.hash == builtin.blocks["tool-guidance"].hash
    }));
}

#[test]
fn assemble_context_keeps_stable_empty_placeholders() {
    let assembly = assemble_context(
        ContextInput {
            environment: EnvironmentSource {
                workspace_path: "/workspace".to_string(),
                platform: "windows".to_string(),
                current_date: "2026-05-14".to_string(),
            },
            project_instructions: Vec::new(),
            global_memory: None,
            project_memory: None,
            history: Vec::new(),
            tools: Vec::new(),
            models: Vec::new(),
            runtime_blocks: None,
            enable_memory: false,
            agent_instructions: String::new(),
        },
        &builtin_prompt_catalog(),
    )
    .unwrap();

    // [0] project_policy
    match &assembly.prelude_messages[0].blocks[..] {
        [MessageBlock::Text(text)] => {
            assert!(text.contains("<kuku_project_context>"));
            assert!(text.contains("No project instructions found."));
            assert!(!text.contains("<kuku_current_task>"));
        }
        other => panic!("expected project-policy text block, got {other:?}"),
    }

    assert_eq!(1, assembly.prelude_messages.len());
}

#[test]
fn rebuilds_multi_group_tool_history_at_crate_boundary() {
    let temp = tempfile::tempdir().unwrap();
    let events_path = temp.path().join("events.jsonl");
    let mut store = EventStore::open(&events_path).unwrap();

    store
        .append(EventPayload::MessageUser {
            turn: 1,
            ts: "2026-05-13T00:00:00Z".to_string(),
            conversation: "main".to_string(),
            text: "inspect".to_string(),
            source: kuku::InputSource::User,
            delivery: kuku::event::types::MessageDelivery {
                command_id: "input".into(),
                channel: None,
                steering: false,
                values: Vec::new(),
            },
            images: Vec::new(),
        })
        .unwrap();
    store
        .append(EventPayload::ModelResponse {
            conversation: "main".into(),
            turn: 1,
            ts: "2026-05-13T00:00:01Z".to_string(),
            request_id: "req_1".to_string(),
            text: "I will inspect.".to_string(),
            thinking: None,
            stop_reason: kuku::event::ModelStopReason::EndTurn,
            input_tokens_total: Some(10),
            output_tokens_total: None,
        })
        .unwrap();
    store
        .append(EventPayload::ToolCall {
            turn: 1,
            ts: "2026-05-13T00:00:02Z".to_string(),
            conversation: "main".into(),
            request_id: "req_1".to_string(),
            tool_call_id: "tool_b".to_string(),
            index: 1,
            tool: "grep".to_string(),
            args: json!({"name": "grep"}),
        })
        .unwrap();
    store
        .append(EventPayload::ToolCall {
            turn: 1,
            ts: "2026-05-13T00:00:03Z".to_string(),
            conversation: "main".into(),
            request_id: "req_1".to_string(),
            tool_call_id: "tool_a".to_string(),
            index: 0,
            tool: "read".to_string(),
            args: json!({"name": "read"}),
        })
        .unwrap();
    store
        .append(EventPayload::ToolResult {
            turn: 1,
            ts: "2026-05-13T00:00:04Z".to_string(),
            conversation: "main".into(),
            tool_call_id: "tool_a".to_string(),
            status: "ok".to_string(),
            summary: "tool_a summary".to_string(),
            model_content: "read output".to_string(),
            structured: None,
            truncated: false,
        })
        .unwrap();
    store
        .append(EventPayload::ModelResponse {
            conversation: "main".into(),
            turn: 1,
            ts: "2026-05-13T00:00:05Z".to_string(),
            request_id: "req_2".to_string(),
            text: "Done.".to_string(),
            thinking: None,
            stop_reason: kuku::event::ModelStopReason::EndTurn,
            input_tokens_total: Some(12),
            output_tokens_total: None,
        })
        .unwrap();

    let history = rebuild_history(
        &EventStore::replay(&events_path).unwrap(),
        &ConversationAddress::MAIN,
    );
    assert_eq!(
        history,
        vec![
            CanonicalMessage::user_text("inspect"),
            CanonicalMessage::assistant(vec![
                MessageBlock::Text("I will inspect.".to_string()),
                MessageBlock::ToolUse(ToolUse {
                    id: "tool_a".to_string(),
                    name: "read".to_string(),
                    args: json!({"name": "read"}),
                }),
                MessageBlock::ToolUse(ToolUse {
                    id: "tool_b".to_string(),
                    name: "grep".to_string(),
                    args: json!({"name": "grep"}),
                }),
            ]),
            CanonicalMessage::user(vec![
                MessageBlock::ToolResult(ToolResult {
                    tool_call_id: "tool_a".to_string(),
                    status: "ok".to_string(),
                    summary: "tool_a summary".to_string(),
                    model_content: "read output".to_string(),
                    structured: None,
                    truncated: false,
                }),
                MessageBlock::ToolResult(ToolResult {
                    tool_call_id: "tool_b".to_string(),
                    status: "error".to_string(),
                    summary: "tool result missing during replay".to_string(),
                    model_content:
                        "Tool outcome unconfirmed. Inspect side effects before retrying."
                            .to_string(),
                    structured: None,
                    truncated: false,
                }),
            ]),
            CanonicalMessage::assistant(vec![MessageBlock::Text("Done.".to_string())]),
        ]
    );
}

#[test]
fn rebuild_history_replays_non_main_scoped_tool_result() {
    let events = vec![
        kuku::event::StoredEvent {
            id: 1,
            payload: EventPayload::MessageUser {
                ts: "2026-06-09T00:00:01Z".to_string(),
                conversation: "review".to_string(),
                turn: 1,
                text: "inspect".to_string(),
                source: kuku::InputSource::Agent("main".to_string()),
                delivery: kuku::event::types::MessageDelivery {
                    command_id: "input".into(),
                    channel: None,
                    steering: false,
                    values: Vec::new(),
                },
                images: Vec::new(),
            },
        },
        kuku::event::StoredEvent {
            id: 2,
            payload: EventPayload::ToolCall {
                turn: 1,
                ts: "2026-06-09T00:00:02Z".to_string(),
                conversation: "review".to_string(),
                request_id: "req_review_1".to_string(),
                tool_call_id: "toolu_read".to_string(),
                index: 0,
                tool: "read_file".to_string(),
                args: json!({"path": "README.md"}),
            },
        },
        kuku::event::StoredEvent {
            id: 3,
            payload: EventPayload::ToolResult {
                turn: 1,
                ts: "2026-06-09T00:00:03Z".to_string(),
                conversation: "review".to_string(),
                tool_call_id: "toolu_read".to_string(),
                status: "ok".to_string(),
                summary: "read README.md".to_string(),
                model_content: "README contents".to_string(),
                truncated: false,
                structured: None,
            },
        },
    ];

    let review = ConversationAddress::parse("review").unwrap();
    let history = rebuild_history(&events, &review);

    assert_eq!(
        history,
        vec![
            CanonicalMessage::user_text(
                "<kuku_agent_message from=\"main\">\ninspect\n</kuku_agent_message>"
            ),
            CanonicalMessage::assistant(vec![MessageBlock::ToolUse(ToolUse {
                id: "toolu_read".to_string(),
                name: "read_file".to_string(),
                args: json!({"path": "README.md"}),
            })]),
            CanonicalMessage::user(vec![MessageBlock::ToolResult(ToolResult {
                tool_call_id: "toolu_read".to_string(),
                status: "ok".to_string(),
                summary: "read README.md".to_string(),
                model_content: "README contents".to_string(),
                structured: None,
                truncated: false,
            })]),
        ]
    );
}

#[test]
fn rebuilding_the_conversation_ignores_frozen_assets_and_admission_copies() {
    let temp = tempfile::tempdir().unwrap();
    let events_path = temp.path().join("events.jsonl");
    let mut store = EventStore::open(&events_path).unwrap();
    let input = store
        .append(EventPayload::MessageUser {
            conversation: "main".into(),
            turn: 1,
            ts: "t".into(),
            text: "inspect".into(),
            source: kuku::InputSource::User,
            delivery: kuku::event::types::MessageDelivery {
                command_id: "input".into(),
                channel: None,
                steering: false,
                values: Vec::new(),
            },
            images: Vec::new(),
        })
        .unwrap();
    store
        .append(EventPayload::ContextSkills {
            conversation: "main".into(),
            turn: 1,
            ts: "t".into(),
            catalog_id: "skill-catalog".into(),
        })
        .unwrap();
    let segment = store
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.context_segment", "agent":"main",
            "prelude":[CanonicalMessage::user_text("review instructions")],
            "project_instruction_sources":[{"path":"AGENTS.md","hash":"sha256:one"}]
        })))
        .unwrap();
    store
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.context_admitted", "agent":"main", "segment":segment.id,
            "ordinal":0, "turn":1, "origin":"input", "admitted_at":input.id,
            "source_head":input.id, "message":CanonicalMessage::user_text("inspect")
        })))
        .unwrap();
    store
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.step_prepared", "agent":"main", "segment":segment.id,
            "context_head":1, "source_head":input.id
        })))
        .unwrap();
    store
        .append(EventPayload::ModelResponse {
            conversation: "main".into(),
            turn: 1,
            ts: "t".into(),
            request_id: "req_1".into(),
            text: "done".into(),
            thinking: None,
            stop_reason: kuku::event::ModelStopReason::EndTurn,
            input_tokens_total: None,
            output_tokens_total: None,
        })
        .unwrap();

    let events = EventStore::replay(&events_path).unwrap();
    assert_eq!(
        rebuild_history(&events, &ConversationAddress::MAIN),
        vec![
            CanonicalMessage::user_text("inspect"),
            CanonicalMessage::assistant(vec![MessageBlock::Text("done".into())]),
        ]
    );
}
