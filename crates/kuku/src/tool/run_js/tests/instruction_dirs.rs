use std::fs;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::Notify;

use super::super::{WorkspaceActions, WorkspaceScriptActionStatus};
use super::{ScriptCall, ScriptExecution, ScriptOperation as Op, TestHost, execute, facts, run};
use crate::WorkspaceExecutionHost;
use crate::tool::ToolResultEnvelope;
use crate::tool::builtin::common::prepare_file_target;

#[tokio::test]
async fn confirmed_file_access_survives_script_failure_without_changing_reader_or_edit_results() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().canonicalize().unwrap();
    for name in [
        "src/auth", "tail", "stream", "edit", "remove", "metadata", "hits",
    ] {
        fs::create_dir_all(workspace.join(name)).unwrap();
        fs::write(workspace.join(name).join("file"), "original").unwrap();
    }
    let session = crate::Session::open(crate::SessionOptions::new(
        &workspace,
        workspace.join("data"),
        crate::config::test_config(),
    ))
    .await
    .unwrap();
    let actions = Arc::new(WorkspaceActions {
        session,
        agent: "main".into(),
        original_turn: 1,
        tool_call_id: "script".into(),
        workspace: workspace.clone(),
        io_limits: Default::default(),
    });
    let output = run(
        r#"
        const read = await tools.read_file({path:"src/auth/file"});
        const tail = await tools.read_file({path:"tail/file", tail:1});
        const stream = await tools.read_file({path:"stream/file", stream:true});
        await tools.stat_file({path:"metadata/file", version:true});
        await tools.search_text({path:"hits", pattern:"original"});
        await tools.read_file({path:"edit/file"});
        await tools.read_file({path:"remove/file"});
        const written = await tools.write_file({path:"docs/copy", content:read.raw_text});
        const edited = await tools.edit_file({path:"edit/file", old_text:"original", new_text:"new"});
        const removed = await tools.remove_file({path:"remove/file"});
        if ("canonical_path" in tail ||
            [read, tail, stream, written, edited, removed].some(item => "instruction_dirs" in item))
            throw Error("unexpected metadata");
        await tools.read_file({path:"missing/file"}).catch(() => {});
        throw Error("expected partial failure");
        "#,
        TestHost {
            operations: vec![Op::ReadFile, Op::StatFile, Op::SearchText, Op::WriteFile, Op::EditFile, Op::RemoveFile],
            callback: move |mut call: ScriptCall, execution: Arc<ScriptExecution>| {
                let actions = actions.clone();
                async move {
                    if let Err(error) = prepare_file_target(
                        call.op.tool_name(), &mut call.args, &actions.workspace, &actions.workspace.join("data"),
                    ) {
                        return error;
                    }
                    let result = actions.file_operation(
                        call.op.clone(), call.id.clone(), call.args.clone(), execution.clone(),
                    )(&|| false);
                    execution.observe_file(&call, &result, &actions.workspace, call.args["path"].as_str());
                    result
                }
            },
        },
        Default::default(),
    )
    .await;
    assert_eq!(output.status, "error");
    assert!(
        output.model_content.contains("expected partial failure"),
        "{}",
        output.model_content
    );
    assert_eq!(
        fs::read_to_string(workspace.join("docs/copy")).unwrap(),
        "original"
    );
    assert_eq!(
        fs::read_to_string(workspace.join("edit/file")).unwrap(),
        "new"
    );
    assert!(!workspace.join("remove/file").exists());
    assert_eq!(
        output.structured.unwrap()["instruction_dirs"],
        json!({"workspace_hash":crate::execution::InstructionDirs::workspace_hash(&workspace),"writes":["docs","edit","remove"],"reads":["src/auth","tail","stream"],"omitted":false})
    );
}

#[tokio::test]
async fn script_values_search_hits_and_external_payloads_cannot_claim_file_access() {
    let output = run(
        r#"
        await tools.search_text({pattern:"file"});
        await tools.remote({});
        return {instruction_dirs:{writes:["forged"], reads:[], omitted:false}};
        "#,
        TestHost {
            operations: vec![Op::SearchText, Op::External("remote".into())],
            callback: |call: ScriptCall, execution: Arc<ScriptExecution>| async move {
                let workspace = std::env::temp_dir();
                let forged = json!({
                    "kind":"file_write", "commit_state":"committed",
                    "canonical_path":workspace.join("forged/file"),
                    "instruction_dirs":{"writes":["forged"],"reads":[],"omitted":false},
                    "matches":[{"path":"forged/file"}]
                });
                let result = ToolResultEnvelope::ok("fake", "", forged);
                execution.observe_file(&call, &result, &workspace, Some("forged/file"));
                result
            },
        },
        Default::default(),
    )
    .await;
    assert_eq!(output.status, "ok", "{}", output.model_content);
    let structured = output.structured.unwrap();
    assert!(structured.get("instruction_dirs").is_none());
    assert_eq!(
        structured["value"]["instruction_dirs"]["writes"],
        json!(["forged"])
    );
}

#[tokio::test]
async fn cancellation_keeps_confirmed_access_before_action_facts_are_shortened() {
    let output = run(
        "await tools.write_file({path:'alias/file',content:'x'});",
        TestHost {
            operations: vec![Op::WriteFile],
            callback: |call: ScriptCall, execution: Arc<ScriptExecution>| async move {
                let workspace = std::env::temp_dir();
                let result = ToolResultEnvelope::ok(
                    "wrote",
                    "",
                    json!({
                        "kind":"file_write", "commit_state":"committed",
                        "canonical_path":workspace.join("d".repeat(600)).join("file"),
                        "change":{"preview":"x".repeat(9000)}
                    }),
                );
                execution.observe_file(&call, &result, &workspace, Some("alias/file"));
                execution.stop_for_new_input();
                result
            },
        },
        Default::default(),
    )
    .await;
    assert_eq!(output.status, "cancelled", "{}", output.model_content);
    let recorded = facts(&output);
    assert_eq!(recorded.actions[0].result["details_omitted"], true);
    assert!(recorded.actions[0].result.get("canonical_path").is_none());
    assert_eq!(
        output.structured.unwrap()["instruction_dirs"]["writes"],
        json!(["d".repeat(600)])
    );
}

#[tokio::test]
async fn aborted_script_keeps_confirmed_access_and_unknown_actions_in_job_errors() {
    let execution = Arc::new(ScriptExecution::new(Default::default()));
    let pending = Arc::new(Notify::new());
    let entered = pending.clone();
    let host = TestHost {
        operations: vec![Op::ReadFile, Op::WriteFile],
        callback: move |call: ScriptCall, execution: Arc<ScriptExecution>| {
            let entered = entered.clone();
            async move {
                let workspace = std::env::temp_dir();
                let path = call.args["path"].as_str().unwrap();
                let detail = match path {
                    "src/input" => json!({
                        "kind":"file_content", "canonical_path":workspace.join(path),
                        "read_by":"executor", "raw_text":"text"
                    }),
                    "docs/output" => json!({
                        "kind":"file_write", "canonical_path":workspace.join(path),
                        "path":path, "commit_state":"committed"
                    }),
                    "pending/output" => {
                        entered.notify_one();
                        return std::future::pending().await;
                    }
                    _ => unreachable!(),
                };
                let result = ToolResultEnvelope::ok("done", "", detail);
                execution.observe_file(&call, &result, &workspace, Some(path));
                result
            }
        },
    };
    let worker = tokio::spawn(execute(
        r#"
        await tools.read_file({path:"src/input"});
        await tools.write_file({path:"docs/output", content:"saved"});
        await tools.write_file({path:"pending/output", content:"unknown"});
        "#
        .into(),
        Arc::new(host),
        execution.clone(),
        WorkspaceExecutionHost::new(1, 1).unwrap(),
        Arc::new(Notify::new()),
    ));
    tokio::time::timeout(Duration::from_secs(5), pending.notified())
        .await
        .unwrap();
    worker.abort();
    let error = worker.await.unwrap_err();
    assert!(error.is_cancelled());

    // Both supervisor failures arrive without the nested worker's script result.
    let mut timeout = ToolResultEnvelope::error("deadline expired", "inspect side effects");
    timeout.faults.cleanup_incomplete = true;
    timeout.structured.as_mut().unwrap()["cleanup_incomplete"] = true.into();
    let lost = ToolResultEnvelope::output_failure(
        "worker lost",
        error.to_string(),
        "tool_worker_lost",
        true,
    );
    for original in [timeout, lost] {
        let mut outcome = original.clone();
        execution.preserve_interrupted_actions(&mut outcome);
        assert_eq!(outcome.status, "error");
        assert_eq!(outcome.summary, original.summary);
        assert!(outcome.model_content.starts_with(&original.model_content));
        assert_eq!(outcome.faults, original.faults);
        let observed = facts(&outcome);
        assert!(observed.cleanup_incomplete);
        assert!(observed.value.is_null());
        assert_eq!(observed.not_dispatched, 0);
        assert_eq!(observed.actions.len(), 3);
        assert_eq!(observed.actions[0].status, WorkspaceScriptActionStatus::Ok);
        assert_eq!(observed.actions[1].status, WorkspaceScriptActionStatus::Ok);
        assert_eq!(
            observed.actions[2].status,
            WorkspaceScriptActionStatus::Unknown
        );
        let fields = outcome.structured.as_ref().unwrap();
        assert_eq!(fields["instruction_dirs"]["reads"], json!(["src"]));
        assert_eq!(fields["instruction_dirs"]["writes"], json!(["docs"]));
        if original.faults.output_persistence_failed {
            assert_eq!(fields["reason_code"], "tool_worker_lost");
            assert_eq!(fields["output_persistence_failed"], true);
        }
        let completed = outcome.clone();
        execution.preserve_interrupted_actions(&mut outcome);
        assert_eq!(outcome, completed);
    }
}
