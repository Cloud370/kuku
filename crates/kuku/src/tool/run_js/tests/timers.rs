use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::Notify;

use crate::WorkspaceExecutionHost;
use crate::tool::ToolResultEnvelope;

use super::{
    ScriptCall, ScriptExecution, ScriptOperation, TestHost, WorkspaceScriptLimits, empty_host,
    execute, facts, run,
};

#[tokio::test]
async fn timers_run_after_microtasks_allow_host_calls_and_end_with_the_script() {
    let result =
        run(
            r#"
        const seen = [];
        const cancelled = setTimeout(() => seen.push("cancelled"));
        clearTimeout(cancelled);
        const value = await new Promise(resolve => {
            setTimeout((a, b) => {
                seen.push(a);
                setTimeout(() => resolve(tools.read_file({path:b})), 1);
            }, 0, "timer", "app.log");
            Promise.resolve().then(() => seen.push("microtask"));
        });
        setTimeout(() => tools.read_file({path:"late"}), 0);
        return [...seen, value.path];
        "#,
            TestHost {
                operations: vec![ScriptOperation::ReadFile],
                callback: |call: ScriptCall, _| async move {
                    ToolResultEnvelope::ok("read", "", call.args)
                },
            },
            WorkspaceScriptLimits {
                active_operations: 1,
                queued_operations: 1,
                ..Default::default()
            },
        )
        .await;
    assert_eq!("ok", result.status, "{}", result.model_content);
    let facts = facts(&result);
    assert_eq!(json!(["microtask", "timer", "app.log"]), facts.value);
    assert_eq!(facts.actions.len(), 1);
}

#[tokio::test]
async fn timer_can_wake_a_worker_while_another_host_call_is_pending() {
    let signal = Arc::new(Notify::new());
    let output = run(
        r#"
        const first = tools.read_file({path:"waiting"});
        const second = new Promise(resolve => {
            setTimeout(() => resolve(tools.read_file({path:"wake"})), 10);
        });
        const results = await Promise.all([first,second]);
        return results.map(r => r.path);
        "#,
        TestHost {
            operations: vec![ScriptOperation::ReadFile],
            callback: move |call: ScriptCall, _| {
                let signal = signal.clone();
                async move {
                    if call.args["path"] == "waiting" {
                        signal.notified().await;
                    } else {
                        signal.notify_one();
                    }
                    ToolResultEnvelope::ok("read", "", call.args)
                }
            },
        },
        WorkspaceScriptLimits::default(),
    )
    .await;
    assert_eq!("ok", output.status, "{}", output.model_content);
    assert_eq!(json!(["waiting", "wake"]), facts(&output).value);
}

#[tokio::test]
async fn timers_handle_exceptions_queue_bounds_and_script_deadlines() {
    for (code, message) in [
        (
            "setTimeout(()=>{},50); setTimeout(()=>{},50)",
            "timer limit",
        ),
        (
            "await new Promise(() => setTimeout(() => {throw Error('tick')},0))",
            "tick (script line 1",
        ),
        (
            "await new Promise(r => clearTimeout(setTimeout(r,10000)))",
            "no host work",
        ),
    ] {
        let output = execute(
            code.into(),
            empty_host(),
            Arc::new(ScriptExecution::new(WorkspaceScriptLimits {
                active_operations: 1,
                queued_operations: 1,
                ..Default::default()
            })),
            WorkspaceExecutionHost::new(1, 1).unwrap(),
            Arc::new(Notify::new()),
        )
        .await;
        assert_eq!("error", output.status);
        assert!(
            output.model_content.contains(message),
            "{}",
            output.model_content
        );
    }
    let output = run(
        "await new Promise(resolve => setTimeout(resolve, 60000))",
        TestHost {
            operations: vec![],
            callback: |_, _| async { panic!("unexpected host call") },
        },
        WorkspaceScriptLimits {
            timeout_ms: 30,
            ..Default::default()
        },
    )
    .await;
    assert!(facts(&output).timed_out, "{}", output.model_content);
}

#[tokio::test]
async fn cancelling_a_timer_wait_releases_the_worker() {
    let capacity = WorkspaceExecutionHost::new(1, 1).unwrap();
    let cancel = Arc::new(Notify::new());
    let worker = tokio::spawn(execute(
        "await new Promise(resolve => setTimeout(resolve, 60000))".into(),
        empty_host(),
        Arc::new(ScriptExecution::new(WorkspaceScriptLimits::default())),
        capacity.clone(),
        cancel.clone(),
    ));
    tokio::time::timeout(Duration::from_secs(2), async {
        while capacity.metrics().active_workers == 0 {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        cancel.notify_one();
        let output = worker.await.unwrap();
        assert_eq!("cancelled", output.status);
        assert!(!facts(&output).cleanup_incomplete);
        assert_eq!(0, capacity.metrics().active_workers);
    })
    .await
    .expect("cancellation must wake timer waits");
}
