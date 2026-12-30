//! Public client contracts exercised against a separate stdio implementation.

#[path = "client/adapter.rs"]
mod adapter;

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kuku_acp::client::{Error, StdioAgent};
use serde_json::json;
use tokio::sync::Notify;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(15);
const SECRET: &str = "private test argv";

fn peer(root: &Path, mode: &str) -> StdioAgent {
    let program = if cfg!(windows) { "python" } else { "python3" };
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/client/peer.py");
    StdioAgent::new(program, ["-I", "-u", script, mode, SECRET], root)
        .env("PEER_EXPLICIT", "private child value")
        .timeout(WAIT)
}

#[tokio::test]
async fn load_replays_and_streams_before_the_response_with_explicit_permissions() {
    let root = tempfile::tempdir().unwrap();
    let updates = Arc::new(Mutex::new(Vec::new()));
    let seen = updates.clone();
    let client = peer(root.path(), "normal")
        .on_update(move |params| {
            seen.lock().unwrap().push(params.clone());
        })
        .on_permission(|params| async move {
            assert_eq!(params["sessionId"], "loaded");
            assert_eq!(params["toolCall"]["toolCallId"], "write-1");
            Some("once".into())
        })
        .spawn()
        .await
        .unwrap();
    assert_eq!(client.initialization()["protocolVersion"], 1);
    let session = client.load_session("loaded").await.unwrap();
    assert_eq!(session.id(), "loaded");
    assert_eq!(session.setup()["configOptions"], json!([]));
    assert_eq!(
        updates.lock().unwrap()[0]["update"]["content"]["text"],
        "history"
    );
    for (id, value) in [("model", json!("example")), ("allow", json!(false))] {
        let result = session.set_config_option(id, value.clone()).await.unwrap();
        assert_eq!(
            result["configOptions"][0],
            json!({"id":id,"currentValue":value})
        );
    }
    assert_eq!(
        session.prompt("approve").await.unwrap()["stopReason"],
        "end_turn"
    );
    assert_eq!(
        updates.lock().unwrap().last().unwrap()["update"]["content"]["text"],
        "approve"
    );
    assert_eq!(
        session.prompt("error").await.unwrap_err().to_string(),
        "ACP JSON-RPC error -32602"
    );
    assert_eq!(
        session.prompt("next").await.unwrap()["stopReason"],
        "end_turn"
    );
    client.close().await.unwrap();
    assert!(root.path().join("closed").exists());
    assert!(matches!(
        session.prompt("retired").await,
        Err(Error::Closed)
    ));
}

#[tokio::test]
async fn launch_and_capabilities_fail_closed() {
    assert!(matches!(
        peer(Path::new("."), "normal").spawn().await,
        Err(Error::Invalid(_))
    ));
    let root = tempfile::tempdir().unwrap();
    assert!(matches!(
        peer(root.path(), "wrong-version").spawn().await,
        Err(Error::Unsupported(_))
    ));
    for invalid in [false, true] {
        let agent = peer(root.path(), "new-only");
        let client = if invalid {
            agent.on_permission(|_| async { Some("missing".into()) })
        } else {
            agent
        }
        .spawn()
        .await
        .unwrap();
        assert!(matches!(
            client.load_session("loaded").await,
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            client.session_options(None).await,
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            client.list_sessions(None).await,
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            client.resume_session("loaded").await,
            Err(Error::Unsupported(_))
        ));
        let session = client.new_session().await.unwrap();
        assert_eq!(session.id(), "fresh");
        assert!(matches!(session.close().await, Err(Error::Unsupported(_))));
        assert_eq!(
            session.prompt("default").await.unwrap()["stopReason"],
            "end_turn"
        );
        client.close().await.unwrap();
    }
    let client = peer(root.path(), "options-only").spawn().await.unwrap();
    assert!(matches!(
        client.session_options(Some("loaded")).await,
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        client.resume_session("loaded").await,
        Err(Error::Unsupported(_))
    ));
    assert_eq!(
        client.session_options(None).await.unwrap()["configOptions"][0]["currentValue"],
        "default"
    );
    client.close().await.unwrap();
    let client = peer(root.path(), "wrong-workspace").spawn().await.unwrap();
    assert!(matches!(
        client.list_sessions(None).await,
        Err(Error::Protocol(_))
    ));
    client.close().await.unwrap();
}

#[tokio::test]
async fn discover_page_resume_and_close_without_replaying_or_reusing_stale_handles() {
    let root = tempfile::tempdir().unwrap();
    let pending = Arc::new(Notify::new());
    let entered = pending.clone();
    let updates = Arc::new(AtomicUsize::new(0));
    let seen = updates.clone();
    let client = peer(root.path(), "resume-only")
        .on_update(move |_| {
            seen.fetch_add(1, Ordering::Relaxed);
        })
        .on_permission(move |_| {
            entered.notify_one();
            std::future::pending()
        })
        .spawn()
        .await
        .unwrap();
    assert!(matches!(
        client.load_session("loaded").await,
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(
        client.resume_session(" ").await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        client.session_options(Some("")).await,
        Err(Error::Invalid(_))
    ));
    let page = client.list_sessions(None).await.unwrap();
    let id = page["sessions"][0]["sessionId"].as_str().unwrap();
    assert_eq!(id, "loaded");
    let last = client
        .list_sessions(page["nextCursor"].as_str())
        .await
        .unwrap();
    assert_eq!(last["sessions"], json!([]));
    let preview = client.session_options(Some(id)).await.unwrap();
    assert_eq!(preview["configOptions"][0]["currentValue"], "saved");
    let session = client.resume_session(id).await.unwrap();
    assert_eq!(session.id(), id);
    assert_eq!(session.setup()["configOptions"], json!([]));
    assert_eq!(updates.load(Ordering::Relaxed), 0);

    let handle = session.clone();
    let prompt = tokio::spawn(async move { handle.prompt("wait").await });
    timeout(WAIT, pending.notified()).await.unwrap();
    session.close().await.unwrap();
    assert_eq!(prompt.await.unwrap().unwrap()["stopReason"], "cancelled");
    assert!(root.path().join("cancelled").exists());
    let reopened = client.resume_session(id).await.unwrap();
    assert!(matches!(session.prompt("stale").await, Err(Error::Closed)));
    assert!(matches!(
        session.set_config_option("model", "stale").await,
        Err(Error::Closed)
    ));
    assert_eq!(
        reopened.prompt("next").await.unwrap()["stopReason"],
        "end_turn"
    );
    reopened.close().await.unwrap();
    client.close().await.unwrap();
}

#[tokio::test]
async fn dropping_a_queued_close_allows_retry_without_cancelling_another_session() {
    let root = tempfile::tempdir().unwrap();
    let pending = Arc::new(Notify::new());
    let entered = pending.clone();
    let client = peer(root.path(), "resume-only")
        .on_permission(move |_| {
            entered.notify_one();
            std::future::pending()
        })
        .spawn()
        .await
        .unwrap();
    let a = client.resume_session("loaded").await.unwrap();
    let retry = a.clone();
    let b = client.new_session().await.unwrap();
    let active = b.clone();
    let prompt = tokio::spawn(async move { active.prompt("wait").await });
    timeout(WAIT, pending.notified()).await.unwrap();
    assert!(timeout(Duration::from_millis(20), a.close()).await.is_err());
    assert!(!prompt.is_finished());
    b.cancel().await.unwrap();
    assert_eq!(prompt.await.unwrap().unwrap()["stopReason"], "cancelled");
    retry.close().await.unwrap();
    let reopened = client.resume_session(a.id()).await.unwrap();
    assert!(matches!(a.prompt("retired").await, Err(Error::Closed)));
    assert_eq!(b.prompt("next").await.unwrap()["stopReason"], "end_turn");
    b.close().await.unwrap();
    reopened.close().await.unwrap();
    client.close().await.unwrap();
}

#[tokio::test]
async fn rejected_close_restores_clones_and_a_dispatched_close_outlives_its_caller() {
    let root = tempfile::tempdir().unwrap();
    let client = peer(root.path(), "reject-close").spawn().await.unwrap();
    let session = client.resume_session("loaded").await.unwrap();
    let retry = session.clone();
    assert!(matches!(session.close().await, Err(Error::Remote(-32603))));
    assert_eq!(
        retry.prompt("next").await.unwrap()["stopReason"],
        "end_turn"
    );
    // The driver has already offered its idle slot. Hand off the close and
    // drop the response future before the driver runs again.
    tokio::select! {
        biased;
        result = retry.close() => panic!("unexpected synchronous close: {result:?}"),
        () = std::future::ready(()) => {}
    }
    let reopened = client.resume_session(session.id()).await.unwrap();
    assert!(matches!(session.close().await, Err(Error::Closed)));
    reopened.close().await.unwrap();
    client.close().await.unwrap();
}

#[tokio::test]
async fn peer_withdrawal_and_early_stop_settle_only_the_pending_permission() {
    let root = tempfile::tempdir().unwrap();
    let decide = Arc::new(Notify::new());
    let signal = decide.clone();
    let client = peer(root.path(), "normal")
        .on_update(move |params| {
            if params["update"]["content"]["text"] == "decide now" {
                signal.notify_one();
            }
        })
        .on_permission(move |_| {
            let decide = decide.clone();
            async move {
                decide.notified().await;
                Some("once".into())
            }
        })
        .spawn()
        .await
        .unwrap();
    let session = client.new_session().await.unwrap();
    assert_eq!(
        session.prompt("withdraw").await.unwrap()["stopReason"],
        "end_turn"
    );
    assert_eq!(
        session.prompt("stop-early").await.unwrap()["stopReason"],
        "cancelled"
    );
    assert_eq!(
        session.prompt("next").await.unwrap()["stopReason"],
        "end_turn"
    );
    client.close().await.unwrap();
}

#[tokio::test]
async fn oversized_request_is_rejected_without_writing_a_partial_frame() {
    let root = tempfile::tempdir().unwrap();
    let client = peer(root.path(), "normal").spawn().await.unwrap();
    let session = client.new_session().await.unwrap();
    // JSON escapes make the frame larger than its input string.
    let escaped = "\n".repeat(4 * 1024 * 1024);
    assert!(matches!(
        session.prompt(&escaped).await,
        Err(Error::Invalid(_))
    ));
    assert_eq!(
        session.prompt("next").await.unwrap()["stopReason"],
        "end_turn"
    );
    client.close().await.unwrap();
    assert_eq!(
        fs::read_to_string(root.path().join("calls"))
            .unwrap()
            .trim(),
        "next"
    );
}

#[tokio::test]
async fn cancellation_drains_pending_permission_before_the_next_prompt() {
    for drop_prompt in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let pending = Arc::new(Notify::new());
        let entered = pending.clone();
        let client = peer(root.path(), "normal")
            .on_permission(move |_| {
                entered.notify_one();
                std::future::pending()
            })
            .spawn()
            .await
            .unwrap();
        let session = client.new_session().await.unwrap();
        session.cancel().await.unwrap();
        let handle = session.clone();
        let prompt = tokio::spawn(async move { handle.prompt("wait").await });
        timeout(WAIT, pending.notified()).await.unwrap();
        if drop_prompt {
            prompt.abort();
            assert!(prompt.await.unwrap_err().is_cancelled());
        } else {
            session.cancel().await.unwrap();
            assert_eq!(prompt.await.unwrap().unwrap()["stopReason"], "cancelled");
        }
        assert_eq!(
            session.prompt("next").await.unwrap()["stopReason"],
            "end_turn"
        );
        assert!(root.path().join("cancelled").exists());
        client.close().await.unwrap();
    }
}

#[tokio::test]
async fn broken_connections_never_replay_or_accept_late_results() {
    for text in ["crash", "mispaired", "huge", "partial", "hang"] {
        let root = tempfile::tempdir().unwrap();
        let deadline = if text == "hang" {
            Duration::from_secs(2)
        } else {
            WAIT
        };
        let client = peer(root.path(), "normal")
            .timeout(deadline)
            .spawn()
            .await
            .unwrap();
        let session = client.new_session().await.unwrap();
        let error = session.prompt(text).await.unwrap_err();
        match text {
            "hang" => assert!(matches!(error, Error::Timeout)),
            "crash" => assert!(matches!(error, Error::Disconnected)),
            _ => assert!(matches!(error, Error::Protocol(_))),
        }
        assert!(matches!(session.prompt("retry").await, Err(Error::Closed)));
        client.close().await.unwrap();
        assert_eq!(
            fs::read_to_string(root.path().join("calls"))
                .unwrap()
                .trim(),
            text
        );
    }
}
