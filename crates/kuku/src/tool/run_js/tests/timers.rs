use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::Notify;

use crate::WorkspaceExecutionHost;
use crate::tool::ToolResultEnvelope;

use super::super::vm;
use super::{
    ScriptCall, ScriptExecution, ScriptHost, ScriptOperation, TestHost, WorkspaceScriptLimits,
    empty_host, execute, facts, run,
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

async fn evaluate(code: &str) -> ToolResultEnvelope {
    execute(
        code.into(),
        empty_host(),
        Arc::new(ScriptExecution::new(WorkspaceScriptLimits::default())),
        WorkspaceExecutionHost::new(1, 1).unwrap(),
        Arc::new(Notify::new()),
    )
    .await
}

#[tokio::test]
async fn microtask_throws_reach_the_script_before_success_or_idle() {
    for code in [
        "queueMicrotask(() => {throw Error('lost')}); return true",
        "await new Promise(() => queueMicrotask(() => {throw Error('lost')}))",
        "await new Promise(() => setTimeout(() => queueMicrotask(() => {throw Error('lost')}), 0))",
        "return {toJSON() {queueMicrotask(() => {throw Error('lost')}); return true}}",
        // A custom promise constructor can throw from its reaction job
        // without creating a rejected promise or using queueMicrotask.
        "const p = Promise.resolve(1); p.constructor = { [Symbol.species]: class { constructor(f) { f(() => { throw Error('lost'); }, () => {}); } } }; p.then(x => x); return 42",
    ] {
        let result = evaluate(code).await;
        assert_eq!("error", result.status, "{code} · {}", result.model_content);
        assert!(
            result.model_content.starts_with("lost (script line 1"),
            "{code} · {}",
            result.model_content
        );
    }
    let result = evaluate(
        r#"
        const seen = [];
        try { queueMicrotask(null); } catch (error) { seen.push(error.name); }
        const queued = queueMicrotask(function () {
            seen.push(this === globalThis);
            return {then() { seen.push("unexpected"); }};
        });
        Promise.resolve().then(() => seen.push("after"));
        return [queued === undefined, seen];
        "#,
    )
    .await;
    assert_eq!("ok", result.status, "{}", result.model_content);
    assert_eq!(
        facts(&result).value,
        json!([true, ["TypeError", true, "after"]])
    );
}

#[tokio::test]
async fn long_exceptions_keep_the_full_location_within_the_message_budget() {
    for (code, start) in [
        ("throw Error('x'.repeat(10000))", "xxx"),
        (
            "Promise.reject(Error('限'.repeat(10000))); return true",
            "Unhandled promise rejection: 限",
        ),
    ] {
        let result = evaluate(code).await;
        assert_eq!("error", result.status);
        let message = result.model_content;
        assert!(message.starts_with(start), "{message}");
        assert!(message.len() <= 2048, "{} bytes", message.len());
        let (_, column) = message.split_once("… (script line 1, column ").unwrap();
        assert!(column.strip_suffix(')').unwrap().parse::<usize>().unwrap() > 0);
    }
}

#[tokio::test]
async fn unhandled_rejections_are_checked_after_microtasks_and_before_success_or_idle() {
    for code in [
        "Promise.reject(Error('lost')); return true",
        "return {toJSON() {Promise.reject(Error('lost')); return true}}",
        "Promise.resolve().then(() => {throw Error('lost')}); return true",
        "queueMicrotask(async () => {await 0; throw Error('lost')}); return true",
        "await new Promise(() => setTimeout(async () => {throw Error('lost')}, 0))",
        "setTimeout(async () => {throw Error('lost')}, 0); await new Promise(r => setTimeout(r, 15)); return true",
        "const a=Promise.reject(Error('caught')); Promise.reject(Error('lost')); a.catch(()=>{})",
    ] {
        let result = evaluate(code).await;
        assert_eq!("error", result.status, "{code} · {}", result.model_content);
        assert!(
            result.model_content.contains("lost (script line 1"),
            "{}",
            result.model_content
        );
    }
    for code in [
        "const p = Promise.reject('handled'); Promise.resolve().then(() => p.catch(() => {})); return 42",
        "const p = Promise.reject('handled'); await Promise.resolve(); await p.catch(() => {}); return 42",
        "const p = Promise.reject('handled'); queueMicrotask(() => p.catch(() => {})); return 42",
        "await Promise.allSettled([Promise.reject('handled')]); return 42",
    ] {
        let result = evaluate(code).await;
        assert_eq!("ok", result.status, "{}", result.model_content);
        assert_eq!(facts(&result).value, json!(42));
    }
}

#[test]
fn a_ready_host_reply_cannot_extend_the_rejection_checkpoint() {
    let host: Arc<dyn ScriptHost> = Arc::new(TestHost {
        operations: vec![ScriptOperation::StatFile],
        callback: |_, _| async { ToolResultEnvelope::error("unexpected dispatch", "test setup") },
    });
    let check = |ready: bool, reject: &str| {
        let (requests, mut sent) = tokio::sync::mpsc::channel(1);
        let (tx, replies) = std::sync::mpsc::channel();
        if ready {
            tx.send(vm::Reply {
                ordinal: 1,
                response: Err("stat failed"),
            })
            .unwrap();
        }
        let code = format!(
            r#"
            {reject}
            setTimeout(() => {{ throw Error("timer ran"); }}, 0);
            await tools.stat_file({{path:"."}}).catch(() => null);
            p.catch(() => null);
            return 42;
            "#
        );
        let outcome = vm::run(
            code,
            host.methods(),
            Arc::new(ScriptExecution::new(WorkspaceScriptLimits::default())),
            requests,
            replies,
            host.clone(),
        );
        assert_eq!(sent.try_recv().unwrap().ordinal, 1);
        let Err(vm::Failure::Error(message)) = outcome else {
            panic!("ready={ready} · {reject} · {outcome:?}");
        };
        message
    };
    for ready in [false, true] {
        for reject in [
            "const p = Promise.reject(Error('lost'));",
            "let p; queueMicrotask(() => p = Promise.reject(Error('lost')));",
            r#"const p = Promise.reject(Error('lost'));
               for (let i = 0; i < 192; i++) queueMicrotask(() => Promise.reject(i).catch(() => {}));"#,
        ] {
            let message = check(ready, reject);
            assert!(message.contains("lost (script line 2"), "{message}");
        }

        let message = check(
            ready,
            r#"
            const caught = Array.from({length: 1024}, () => Promise.reject("caught"));
            const p = Promise.reject("unsaved");
            for (let i = 0; i < 64; i++) queueMicrotask(() => {});
            queueMicrotask(() => {
                caught.forEach(item => item.catch(() => {}));
                Promise.reject("new").catch(() => {});
            });
            "#,
        );
        assert!(message.contains("saved reason limit exceeded"), "{message}");
    }
}

#[tokio::test]
async fn short_lived_rejections_cannot_starve_a_host_reply() {
    let result =
        run(
            r#"
        let done = false;
        function spin() {
            const p = Promise.reject("handled");
            queueMicrotask(() => {
                if (!done) spin();
                p.catch(() => {});
            });
        }
        spin();
        const file = await tools.stat_file({path: "loop"});
        done = true;
        return file.path;
        "#,
            TestHost {
                operations: vec![ScriptOperation::StatFile],
                callback: |call: ScriptCall, _| async move {
                    ToolResultEnvelope::ok("stat", "", call.args)
                },
            },
            WorkspaceScriptLimits {
                timeout_ms: 500,
                ..Default::default()
            },
        )
        .await;
    assert_eq!("ok", result.status, "{}", result.model_content);
    assert_eq!(facts(&result).value, json!("loop"));
}

#[tokio::test]
async fn rejection_storage_limit_only_bounds_diagnostics() {
    let result = evaluate(
        r#"
        for (const length of [1024, 1025]) {
            await Promise.allSettled(Array.from({length}, () => Promise.reject("handled")));
        }
        return 42;
        "#,
    )
    .await;
    assert_eq!("ok", result.status, "{}", result.model_content);
    assert_eq!(facts(&result).value, json!(42));

    let result = evaluate(
        r#"
        const caught = Array.from({length:1024}, () => Promise.reject("handled"));
        Promise.reject("unsaved");
        await Promise.allSettled(caught);
        return 42;
        "#,
    )
    .await;
    assert_eq!("error", result.status);
    assert!(result.model_content.contains("Unhandled promise rejection"));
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
    for code in [
        "await new Promise(resolve => setTimeout(resolve, 60000))",
        "const again = () => queueMicrotask(again); again(); return true",
    ] {
        let output = run(
            code,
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
        assert!(
            facts(&output).timed_out,
            "{code} · {}",
            output.model_content
        );
    }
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
