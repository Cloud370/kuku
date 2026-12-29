use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use kuku::permission::ToolAuthorization;
use kuku::{AdapterFuture, ToolAccess, ToolAdapter, ToolCancellation, ToolOutput, ToolSpec};

use super::*;

const GOAL: &str = "Record the transaction once.";
const STEERING: &str = "Record it in the temporary ledger.";
const CALL: &str = "ledger-entry";
const RECEIPT: &str = "Confirmed transaction 376.";

#[derive(Debug, Default)]
struct Ledger(AtomicUsize);

impl ToolAdapter for Ledger {
    fn definition(&self) -> ToolSpec {
        ToolSpec::new(
            "record_entry",
            "Record a transaction.",
            json!({
                "type":"object","properties":{"amount":{"type":"integer"}},"required":["amount"]
            }),
            ToolAccess::Write,
        )
    }

    fn execute(
        &self,
        action: ToolAuthorization,
        _: ToolCancellation,
    ) -> AdapterFuture<'_, ToolOutput> {
        Box::pin(async move {
            assert_eq!(action.args, json!({"amount":42}));
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ToolOutput::success(RECEIPT))
        })
    }
}

#[tokio::test]
async fn overflow_keeps_the_unsampled_tool_pair_from_an_intermediate_retry() {
    retry_after_tool(false).await;
}

#[tokio::test]
async fn overflow_never_restores_a_rewound_retry_result() {
    retry_after_tool(true).await;
}

async fn retry_after_tool(rewind: bool) {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    let ledger = Arc::new(Ledger::default());
    config.tools.push(ledger.clone());
    config.config.handoff.enabled = true;
    let session = Session::open(config.clone()).await.unwrap();
    let mut selection = agent();
    selection.tools = Some(vec!["record_entry".into()]);
    session.create_agent("create", "main", selection).unwrap();
    let prior = server
        .mock_async(|when, then| {
            when.method(POST).path(&path);
            then.status(200)
                .body(response(json!({"content": EARLIER_REPLY}), "stop"));
        })
        .await;
    send_and_settle(&session, "prior", &"Earlier findings. ".repeat(800)).await;
    prior.delete_async().await;

    // The goal's only MessageUser belongs to the first failed Turn.
    let first_failure = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).body_contains(GOAL);
            then.status(400).body("first request failed");
        })
        .await;
    session.send(Input::new("goal", "main", GOAL)).unwrap();
    let first = session.wait_for_agent("main").await.unwrap();
    assert_eq!(first.status, AgentStatus::Interrupted);
    first_failure.assert_hits_async(1).await;
    first_failure.delete_async().await;

    let proposal =
        server
            .mock_async(|when, then| {
                when.method(POST)
                    .path(&path)
                    .matches(|req| !contains_tool_pair(&request_body(req), CALL));
                then.status(200).body(response(json!({"tool_calls":[{
            "id":CALL,"type":"function",
            "function":{"name":"record_entry","arguments":json!({"amount":42}).to_string()}
        }]}), "tool_calls"));
            })
            .await;
    let followup_failure = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|req| {
                contains_tool_pair(&request_body(req), CALL) && common::capture_http_request(req)
            });
            then.status(400).body("failed after executing the tool");
        })
        .await;
    if rewind {
        session
            .send(Input {
                activation: Activation::Enqueue,
                ..Input::new("steer", "main", STEERING)
            })
            .unwrap();
    }
    session.advance("main").unwrap();
    let second = session.wait_for_agent("main").await.unwrap();
    assert_eq!(
        second.status,
        AgentStatus::Interrupted,
        "{:?}",
        second.last_error
    );
    assert!(first.turn < second.turn);
    proposal.assert_hits_async(1).await;
    followup_failure.assert_hits_async(1).await;
    proposal.delete_async().await;
    followup_failure.delete_async().await;
    assert_eq!(ledger.0.load(Ordering::SeqCst), 1);
    let sent = common::take_http_requests(&path);
    let [before] = sent.as_slice() else {
        panic!("missing tool follow-up")
    };
    if rewind {
        // Discard the second Turn's work but leave the original goal retryable.
        let target = session
            .events(0, 128)
            .unwrap()
            .into_iter()
            .find(|event| {
                matches!(
                    &event.payload, EventPayload::MessageUser { text, .. } if text == STEERING
                )
            })
            .unwrap();
        session
            .rewind_message("undo", "main", target.id, STEERING, false)
            .unwrap();
    }
    config.session_id = Some(session.id().into());
    session.close().await.unwrap();
    drop(session);

    let overflow = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|req| {
                let body = request_body(req);
                !last_user(&body).is_some_and(|text| text.starts_with("Write a checkpoint"))
                    && !body.to_string().contains("<kuku_checkpoint>")
                    && common::capture_http_request(req)
            });
            then.status(400).json_body(json!({
                "error":{"code":"context_length_exceeded","message":"test overflow"}
            }));
        })
        .await;
    let checkpoint = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|req| {
                last_user(&request_body(req))
                    .is_some_and(|text| text.starts_with("Write a checkpoint"))
                    && common::capture_http_request(req)
            });
            then.status(200)
                .body(response(json!({"content":CHECKPOINT}), "stop"));
        })
        .await;
    let replacement = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|req| {
                request_body(req).to_string().contains("<kuku_checkpoint>")
                    && common::capture_http_request(req)
            });
            then.status(200)
                .body(response(json!({"content":"Done."}), "stop"));
        })
        .await;
    let reopened = Session::open(config).await.unwrap();
    reopened.advance("main").unwrap();
    let third = reopened.wait_for_agent("main").await.unwrap();
    assert_eq!(third.status, AgentStatus::Idle, "{:?}", third.last_error);
    assert!(second.turn < third.turn);
    assert_eq!(ledger.0.load(Ordering::SeqCst), 1);
    overflow.assert_hits_async(1).await;
    checkpoint.assert_hits_async(1).await;
    replacement.assert_hits_async(1).await;
    let events = EventStore::replay(reopened.events_path()).unwrap();
    assert_eq!(
        facts(&events, "runtime.compaction_started", "main")[0]["trigger"],
        "provider_overflow"
    );
    assert_eq!(
        events
            .iter()
            .filter_map(|event| match &event.payload {
                EventPayload::MessageUser { text, turn, .. } if text == GOAL => Some(*turn),
                _ => None,
            })
            .collect::<Vec<_>>(),
        [first.turn.unwrap()]
    );
    let bodies = common::take_http_requests(&path);
    let [rejected, summary, resumed] = bodies.as_slice() else {
        panic!("expected overflow, automatic checkpoint and replacement")
    };
    assert!(resumed.to_string().contains(GOAL));
    if rewind {
        for body in [rejected, summary, resumed] {
            let text = body.to_string();
            assert!(!text.contains(STEERING) && !text.contains(CALL) && !text.contains(RECEIPT));
        }
    } else {
        let native = |body: &Value| {
            body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|msg| msg["role"] == "tool" || msg["tool_calls"].is_array())
                .cloned()
                .collect::<Vec<_>>()
        };
        let pair = native(before);
        assert_eq!(pair.len(), 2);
        assert!(pair[1]["content"].as_str().unwrap().contains(RECEIPT));
        for body in [rejected, resumed] {
            assert!(contains_tool_pair(body, CALL));
            assert_eq!(native(body), pair);
        }
    }
    reopened.close().await.unwrap();
}
