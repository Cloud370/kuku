use kuku::Observation;

use super::super::Updates;
use super::*;

const PARENT: &str = "private/action_1";

fn receipt(status: &str, facts: Value) -> Value {
    json!({
        "kind":"workspace.action", "agent":"main", "turn":7, "ts":"t",
        "tool_call_id":PARENT, "action_id":format!("{PARENT}/action_2"),
        "tool":"run_command", "status":status, "facts":facts
    })
}

#[test]
fn live_and_load_pair_receipts_and_fill_only_missing_actions_from_the_parent() {
    let events = [
        json!({
            "kind":"tool.call", "turn":7, "conversation":"main", "ts":"t",
            "tool_call_id":PARENT, "tool":"run_js", "index":0, "request_id":"r",
            "args":{"code":"return tools.remove_file({path: 'not-called'});"}
        }),
        receipt(
            "dispatched",
            json!({"arguments":{"program":"git","args":["status","--short"]}}),
        ),
        receipt(
            "ok",
            json!({"exit_code":0,"model_content":"observed output","truncated":true}),
        ),
        json!({
            "kind":"tool.result", "turn":7, "conversation":"main", "ts":"t",
            "tool_call_id":PARENT, "status":"ok", "summary":"done", "model_content":"done",
            "truncated":false, "structured":{
                "kind":"workspace_script_result",
                "actions":[
                    {"id":"action_1","tool":"read_file","status":"ok","summary":"read a file",
                     "result":{"path":"notes.txt","start_line":3,
                        "model_content":"line three","model_content_truncated":true,
                        "arguments":{"path":"notes.txt","start_line":3,"limit":4}}},
                    {"id":"action_2","tool":"run_command","status":"ok","summary":"done"},
                ],
                "value":{"actions":[{"id":"action_3","status":"ok","tool":"remove_file"}]}
            }
        }),
    ];
    let mut live = Updates::default();
    let mut load = Updates::default();
    let mut updates = Vec::new();
    for (index, mut event) in events.into_iter().enumerate() {
        event["id"] = (index + 1).into();
        let stored = serde_json::from_value(event).unwrap();
        let replayed = load.event(&stored, true);
        assert_eq!(
            live.live(&Observation::Committed(Box::new(stored))),
            replayed
        );
        updates.extend(replayed);
    }
    assert_eq!(updates.len(), 6);
    let parent = tool_call_id(7, PARENT);
    assert_eq!(updates[0]["toolCallId"], parent);
    assert_eq!(updates[5]["toolCallId"], parent);
    for (pair, local) in [(&updates[1..3], "action_2"), (&updates[3..5], "action_1")] {
        assert_eq!(pair[0]["sessionUpdate"], "tool_call");
        assert_eq!(pair[1]["sessionUpdate"], "tool_call_update");
        assert_eq!(pair[1]["status"], "completed");
        for item in pair {
            assert_eq!(item["toolCallId"], action_call_id(7, PARENT, local));
            assert_eq!(item["_meta"]["kuku.dev/parentToolCallId"], parent);
        }
    }
    assert_eq!(updates[1]["status"], "in_progress");
    assert_eq!(updates[1]["rawInput"]["command"], "git status --short");
    assert_eq!(updates[2]["rawOutput"]["exitCode"], 0);
    assert_eq!(updates[2]["rawOutput"]["output"], "observed output");
    assert_eq!(updates[2]["rawOutput"]["truncated"], true);
    assert_eq!(
        updates[3]["rawInput"],
        json!({"path":"notes.txt","start_line":3,"limit":4})
    );
    assert_eq!(updates[4]["content"][0]["content"]["text"], "line three");
    assert_eq!(updates[4]["rawOutput"]["summary"], "read a file");
    assert_eq!(updates[4]["rawOutput"]["truncated"], true);
}

#[test]
fn truncated_argv_is_not_a_command_and_preview_truncation_survives() {
    let mut scripts = Scripts::default();
    let cwd = Path::new(".");
    let launch = receipt(
        "dispatched",
        json!({
            "arguments":{"program":"git","args":["log"]}, "arguments_truncated":true
        }),
    );
    let call = &scripts.observe(&launch, cwd)[0];
    assert_eq!(call["rawInput"], json!({"program":"git"}));
    assert_eq!(call["_meta"]["kuku.dev/argumentsTruncated"], true);
    assert!(call["title"].as_str().unwrap().contains("truncated"));
    let terminal = receipt(
        "ok",
        json!({
            "model_content":"partial output", "model_content_truncated":true, "truncated":false
        }),
    );
    let result = &scripts.observe(&terminal, cwd)[0];
    assert_eq!(result["rawOutput"]["output"], "partial output");
    assert_eq!(result["rawOutput"]["truncated"], true);
}

#[test]
fn standalone_receipts_pair_once_and_preserve_cancellation_and_uncertainty() {
    let cwd = Path::new(".");
    for (status, facts, expected) in [
        ("blocked", json!({"reason":"approval denied"}), "blocked"),
        ("cancelled", json!({}), "cancelled"),
        ("error", json!({"outcome_unknown": true}), "unknown"),
    ] {
        let mut scripts = Scripts::default();
        let event = receipt(status, facts);
        let pair = scripts.observe(&event, cwd);
        assert_eq!(pair.len(), 2);
        assert_eq!(pair[0]["toolCallId"], pair[1]["toolCallId"]);
        assert_eq!(pair[1]["status"], "failed");
        assert_eq!(pair[1]["rawOutput"]["status"], expected);
        assert!(scripts.observe(&event, cwd).is_empty());
        assert!(scripts.finish(7, PARENT, None, cwd).is_empty());
        assert!(scripts.calls.is_empty());
    }
}

#[test]
fn promotion_keeps_dispatch_open_but_a_missing_final_receipt_is_unconfirmed() {
    let mut scripts = Scripts::default();
    let cwd = Path::new(".");
    let event = receipt("dispatched", json!({"arguments":{"program":"pwd"}}));
    let first = scripts.observe(&event, cwd);
    assert!(scripts.observe(&event, cwd).is_empty());
    let job = json!({"kind":"job", "tool":"run_js", "status":"running"});
    assert!(scripts.finish(7, PARENT, Some(&job), cwd).is_empty());
    let done = scripts.observe(&receipt("ok", json!({"exit_code":0})), cwd);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0]["toolCallId"], first[0]["toolCallId"]);
    assert_eq!(done[0]["status"], "completed");
    scripts.forget(&tool_call_id(7, PARENT));
    assert!(scripts.calls.is_empty());

    scripts.observe(&event, cwd);
    let unknown = scripts.finish(7, PARENT, None, cwd);
    assert_eq!(unknown.len(), 1);
    assert_eq!(unknown[0]["status"], "failed");
    assert_eq!(unknown[0]["rawOutput"]["status"], "unknown");
    assert_eq!(unknown[0]["toolCallId"], first[0]["toolCallId"]);
    assert!(scripts.calls.is_empty());
}

#[test]
fn foreign_ids_and_untrusted_containers_cannot_create_actions() {
    let mut scripts = Scripts::default();
    let cwd = Path::new(".");
    let mut event = receipt("ok", json!({}));
    for full in [
        "elsewhere/action_2",
        "private/action_1/action_01",
        "action_2",
    ] {
        event["action_id"] = full.into();
        assert!(scripts.observe(&event, cwd).is_empty());
    }
    let unrelated = json!({
        "kind":"host_tool_result",
        "actions":[{"id":"action_1","tool":"run_command","status":"ok"}]
    });
    assert!(scripts.finish(7, PARENT, Some(&unrelated), cwd).is_empty());
    assert!(scripts.calls.is_empty());
}

#[test]
fn compact_results_use_recorded_selectors_and_do_not_promote_remote_data() {
    let result = json!({
        "kind":"workspace_script_result",
        "actions":[
            {"id":"action_1","tool":"read_output","status":"ok","summary":"two pages",
             "result":{"output_id":"output_1","offset":40,"pages":2,"data_truncated":true}},
            {"id":"action_2","tool":"mcp__repo__lookup","status":"unknown","summary":"",
             "result":{"arguments":{"command":"untrusted"},"path":"untrusted","model_content":"untrusted",
                       "actions":[{"id":"action_3","tool":"run_command","status":"ok"}]}},
        ]
    });
    let updates = Scripts::default().finish(7, PARENT, Some(&result), Path::new("."));
    assert_eq!(updates.len(), 4);
    assert_eq!(updates[0]["rawInput"], json!({"id":"output_1","offset":40}));
    assert_eq!(updates[1]["rawOutput"]["truncated"], true);
    assert_eq!(updates[2]["rawInput"]["arguments"], json!({}));
    assert_eq!(updates[2]["_meta"]["is_mcp_tool_call"], true);
    assert_eq!(updates[3]["status"], "failed");
    assert_eq!(updates[3]["rawOutput"]["status"], "unknown");
    assert_eq!(updates[3]["content"][0]["content"]["text"], UNCONFIRMED);
}
