use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use kuku::permission::ToolAuthorization;
use kuku::{AdapterFuture, ToolAccess, ToolAdapter, ToolCancellation, ToolOutput, ToolSpec};

use super::*;

const GOAL: &str = "Record the transaction once.";
const STEERING: &str = "Record it in the temporary ledger.";
const CALL: &str = "ledger-entry";
const RECEIPT: &str = "Confirmed transaction 376.";
const ACK: &str = "Transaction 376 has been recorded. Do not record it again.";
const READ: &str = "ledger-read";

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
    retry_after_tool(Retry::Overflow).await;
}

#[tokio::test]
async fn overflow_never_restores_a_rewound_retry_result() {
    retry_after_tool(Retry::Rewind).await;
}

#[tokio::test]
async fn switching_routes_keeps_the_tool_pair_after_repeated_empty_retries() {
    retry_after_tool(Retry::Switch).await;
}

#[tokio::test]
async fn switching_routes_keeps_the_checkpoint_from_an_intermediate_retry() {
    retry_after_tool(Retry::CheckpointSwitch).await;
}

enum Retry {
    Overflow,
    Rewind,
    Switch,
    CheckpointSwitch,
}

async fn retry_after_tool(case: Retry) {
    let rewind = matches!(case, Retry::Rewind);
    let compact = matches!(case, Retry::CheckpointSwitch);
    let switch = matches!(case, Retry::Switch) || compact;
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    let ledger = Arc::new(Ledger::default());
    config.tools.push(ledger.clone());
    config.config.handoff.enabled = true;
    if switch {
        super::super::add_alternate_connection(&mut config);
    }
    let session = Session::open(config.clone()).await.unwrap();
    let mut selection = agent();
    selection.tools = Some(vec!["record_entry".into()]);
    if compact {
        std::fs::write(
            workspace.path().join("ledger.txt"),
            "New entries may take 10 minutes to appear.",
        )
        .unwrap();
        selection.tools.as_mut().unwrap().push("read_file".into());
    }
    session
        .create_agent("create", "main", selection.clone())
        .unwrap();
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
    // Make the receipt eligible for summarization. Only the read pair
    // remains unsampled when the following retry needs a checkpoint.
    let read = if compact {
        Some(
            server
                .mock_async(|when, then| {
                    when.method(POST).path(&path).matches(|req| {
                        let body = request_body(req);
                        contains_tool_pair(&body, CALL) && !contains_tool_pair(&body, READ)
                    });
                    let call = json!({"id":READ,"type":"function","function":{
                        "name":"read_file","arguments":json!({"path":"ledger.txt"}).to_string()
                    }});
                    then.status(200)
                        .body(response(json!({"tool_calls":[call]}), "tool_calls"));
                })
                .await,
        )
    } else {
        None
    };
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
    proposal.delete_async().await;
    followup_failure.assert_hits_async(1).await;
    followup_failure.delete_async().await;
    assert_eq!(ledger.0.load(Ordering::SeqCst), 1);
    let sent = common::take_http_requests(&path);
    let before = &sent[0];
    if let Some(read) = read {
        read.assert_hits_async(1).await;
        read.delete_async().await;
        assert!(contains_tool_pair(before, READ));
    }
    if compact {
        let [_, summary, replacement] = retry_with_checkpoint(&session, &server, &path, true).await;
        assert!(summary.to_string().contains(RECEIPT));
        assert!(replacement.to_string().contains(ACK));
        assert!(!contains_tool_pair(&replacement, CALL));
    }
    if switch {
        // Each empty retry adds a stop notice in a Turn without any input.
        let failure = server
            .mock_async(|when, then| {
                when.method(POST).path(&path);
                then.status(400).body("retry failed");
            })
            .await;
        for _ in 0..config.config.handoff.keep_turns {
            session.advance("main").unwrap();
            assert_eq!(
                session.wait_for_agent("main").await.unwrap().status,
                AgentStatus::Interrupted
            );
        }
        failure
            .assert_hits_async(config.config.handoff.keep_turns)
            .await;
        failure.delete_async().await;
    }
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

    if switch {
        let answer = server
            .mock_async(|when, then| {
                when.method(POST)
                    .path(&path)
                    .matches(common::capture_http_request);
                then.status(200)
                    .body(response(json!({"content":"Done."}), "stop"));
            })
            .await;
        let reopened = Session::open(config).await.unwrap();
        selection.connection = Some("other".into());
        selection.model = Some("context-fixture".into());
        reopened
            .configure_agent("switch", "main", selection)
            .unwrap();
        reopened.advance("main").unwrap();
        idle(&reopened, "main").await;
        answer.assert_hits_async(1).await;
        let resumed = &common::take_http_requests(&path)[0];
        let messages = resumed["messages"].as_array().unwrap();
        assert!(!resumed["messages"].to_string().contains(EARLIER_REPLY));
        assert_eq!(messages.iter().filter(|m| m["content"] == GOAL).count(), 1);
        let (pair, confirmation) = if compact {
            (READ, ACK)
        } else {
            (CALL, RECEIPT)
        };
        assert_eq!(
            messages
                .iter()
                .filter(|m| m["tool_calls"][0]["id"] == pair)
                .count(),
            1
        );
        assert!(contains_tool_pair(resumed, pair));
        assert_eq!(
            resumed["messages"]
                .to_string()
                .matches(confirmation)
                .count(),
            1
        );
        assert_eq!(ledger.0.load(Ordering::SeqCst), 1);
        reopened.close().await.unwrap();
        return;
    }

    let reopened = Session::open(config).await.unwrap();
    let bodies = retry_with_checkpoint(&reopened, &server, &path, false).await;
    assert!(second.turn < reopened.agent("main").unwrap().turn);
    assert_eq!(ledger.0.load(Ordering::SeqCst), 1);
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
    let [rejected, summary, resumed] = &bodies;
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

async fn retry_with_checkpoint(
    session: &Session,
    server: &MockServer,
    path: &str,
    interrupt: bool,
) -> [Value; 3] {
    let summary = if interrupt { ACK } else { CHECKPOINT };
    let overflow = server
        .mock_async(|when, then| {
            when.method(POST).path(path).matches(|req| {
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
            when.method(POST).path(path).matches(|req| {
                last_user(&request_body(req))
                    .is_some_and(|text| text.starts_with("Write a checkpoint"))
                    && common::capture_http_request(req)
            });
            then.status(200)
                .body(response(json!({"content":summary}), "stop"));
        })
        .await;
    let replacement = server
        .mock_async(|when, then| {
            when.method(POST).path(path).matches(|req| {
                request_body(req).to_string().contains("<kuku_checkpoint>")
                    && common::capture_http_request(req)
            });
            if interrupt {
                then.status(400).body("failed after checkpoint");
            } else {
                then.status(200)
                    .body(response(json!({"content":"Done."}), "stop"));
            }
        })
        .await;
    session.advance("main").unwrap();
    let state = session.wait_for_agent("main").await.unwrap();
    let expected = if interrupt {
        AgentStatus::Interrupted
    } else {
        AgentStatus::Idle
    };
    assert_eq!(state.status, expected, "{:?}", state.last_error);
    for step in [overflow, checkpoint, replacement] {
        step.assert_hits_async(1).await;
        step.delete_async().await;
    }
    common::take_http_requests(path)
        .try_into()
        .expect("overflow, checkpoint and replacement")
}
