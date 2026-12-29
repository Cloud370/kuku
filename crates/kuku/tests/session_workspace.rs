mod common;
#[path = "session_workspace/history_restore.rs"]
mod history_restore;
#[path = "session_workspace/media.rs"]
mod media;
#[path = "session_workspace/retained_return.rs"]
mod retained_return;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

use kuku::event::{EventPayload, ModelStopReason};
use kuku::execution::{WorkspaceActionReceipt, WorkspaceActionState};
use kuku::permission::{AuthorizationDecision, ToolAuthorization, ToolAuthorizer};
use kuku::{
    AdapterFuture, AgentConfig, AgentStatus, Input, ModelAdapter, ModelEvent, ModelRequest,
    ModelStream, Session, SessionOptions, WorkspaceExecutionHost, WorkspaceScriptActionStatus,
    WorkspaceScriptFacts, WorkspaceScriptOperation,
};
use serde_json::{Value, json};

#[derive(Debug)]
struct ScriptModel {
    code: &'static str,
    repeated_id_code: Option<&'static str>,
}

impl ModelAdapter for ScriptModel {
    fn stream(&self, request: ModelRequest) -> AdapterFuture<'_, ModelStream> {
        Box::pin(async move {
            assert_eq!(kuku::config::ProviderFormat::Anthropic, request.protocol);
            let completed = request.body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message["role"] == "user")
                .filter_map(|message| message["content"].as_array())
                .flatten()
                .any(|block| block["type"] == "tool_result" && block["tool_use_id"] == "script");
            let code = if completed {
                self.repeated_id_code
            } else {
                Some(self.code)
            };
            let mut events = vec![ModelEvent::StreamStart {
                request_id: "workspace-test".into(),
            }];
            if let Some(code) = code {
                events.extend([
                    ModelEvent::ToolCallStart {
                        index: 0,
                        id: "script".into(),
                        name: "run_js".into(),
                    },
                    ModelEvent::ToolCallArgDelta {
                        index: 0,
                        fragment: json!({"code":code}).to_string(),
                    },
                    ModelEvent::ToolCallStop { index: 0 },
                    ModelEvent::StopReason {
                        reason: ModelStopReason::ToolUse,
                    },
                ]);
            } else {
                events.extend([
                    ModelEvent::TextDelta {
                        text: "done".into(),
                    },
                    ModelEvent::StopReason {
                        reason: ModelStopReason::EndTurn,
                    },
                ]);
            }
            events.push(ModelEvent::StreamEnd);
            Ok(Box::pin(tokio_stream::iter(events.into_iter().map(Ok))) as ModelStream)
        })
    }
}

#[derive(Debug)]
struct Gate;
impl ToolAuthorizer for Gate {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        assert_eq!(action.agent, "main");
        Ok(
            if action.tool.name == "write_file"
                && action.args["path"].as_str().map(std::path::Path::new)
                    == Some(std::path::Path::new("denied/nested/forbidden.txt"))
            {
                AuthorizationDecision::Deny
            } else if action.tool.name == "edit_file" && action.args["path"] == "approval.txt" {
                AuthorizationDecision::Defer
            } else {
                AuthorizationDecision::Allow
            },
        )
    }
}

fn options(
    work: &tempfile::TempDir,
    data: &tempfile::TempDir,
    code: &'static str,
) -> SessionOptions {
    let mut options = SessionOptions::new(work.path(), data.path(), common::test_config());
    options.model_adapter = Some(Arc::new(ScriptModel {
        code,
        repeated_id_code: None,
    }));
    options.authorizer = Arc::new(Gate);
    options.workspace_host = WorkspaceExecutionHost::new(1, 2).unwrap();
    options
}

async fn start(options: SessionOptions) -> Session {
    let session = Session::open(options).await.unwrap();
    session
        .create_agent("new", "main", AgentConfig::default())
        .unwrap();
    session
        .send(Input::new("input", "main", "execute workspace task"))
        .unwrap();
    session
}

async fn until<T>(mut probe: impl FnMut() -> Option<T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Some(value) = probe() {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("public Session did not reach expected state")
}

#[derive(Debug)]
struct OccupyWorker {
    tool: &'static str,
    held: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    entered: tokio::sync::Notify,
}

impl ToolAuthorizer for OccupyWorker {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        if action.tool.name == self.tool {
            let held = self.held.lock().unwrap().take().unwrap();
            tokio::task::spawn_blocking(move || {
                let _ = held.recv_timeout(Duration::from_secs(10));
            });
            self.entered.notify_one();
        }
        Ok(AuthorizationDecision::Allow)
    }
}

fn single_blocking_worker() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
}

#[test]
fn queued_script_write_cannot_start_after_its_workspace_deadline() {
    single_blocking_worker().block_on(async {
        let work = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let (release, held) = std::sync::mpsc::channel();
        let mut options = options(
            &work,
            &data,
            r#"await tools.write_file({path:"expired.txt",content:"late"}).catch(() => {});"#,
        );
        options.authorizer = Arc::new(OccupyWorker {
            tool: "write_file",
            held: Mutex::new(Some(held)),
            entered: Default::default(),
        });
        options.limits.workspace_io.queue_timeout_ms = std::num::NonZeroU64::new(30).unwrap();
        let session = start(options).await;
        let facts = until(|| script_facts(&session)).await;
        let _ = release.send(());
        assert_eq!("workspace I/O queue timed out", facts.actions[0].summary);
        session.close().await.unwrap();
        assert!(!work.path().join("expired.txt").exists());
    });
}

#[test]
fn cancelling_a_job_with_a_queued_output_read_needs_no_cleanup_review() {
    single_blocking_worker().block_on(async {
        let work = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let (release, held) = std::sync::mpsc::channel();
        let mut options = options(
            &work,
            &data,
            r#"
            await tools.save_value({name:"log", value:"hello"});
            await tools.read_output({name:"log"});
        "#,
        );
        let gate = Arc::new(OccupyWorker {
            tool: "read_output",
            held: Mutex::new(Some(held)),
            entered: Default::default(),
        });
        options.authorizer = gate.clone();
        options.limits.job_foreground_wait_ms = 1;
        options.background_activation = kuku::Activation::Enqueue;
        let session = start(options).await;
        tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
            .await
            .expect("script reached the output reader");
        let job = until(|| session.jobs(Some("main"), None).unwrap().jobs.pop()).await;
        assert_eq!(kuku::JobStatus::Running, job.status);
        let cancelled = tokio::time::timeout(
            Duration::from_secs(2),
            session.cancel_job("main", &job.id, kuku::StopRequester::User),
        )
        .await
        .expect("read cancellation waited for a blocking worker")
        .unwrap();
        assert_eq!(kuku::JobStatus::Cancelled, cancelled.status);
        assert!(!cancelled.result.unwrap().cleanup_incomplete);
        assert!(
            session
                .agent("main")
                .unwrap()
                .job_needing_review()
                .is_none()
        );
        release.send(()).unwrap();
        session.close().await.unwrap();
    });
}

#[tokio::test]
async fn script_approval_wait_is_outside_file_and_output_io_deadlines() {
    const BUDGET_MS: u64 = 200;
    #[derive(Debug, Default)]
    struct ReviewReads(AtomicUsize);

    impl ToolAuthorizer for ReviewReads {
        fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
            if matches!(
                action.tool.name.as_str(),
                "read_file" | "read_output" | "search_output"
            ) {
                if self.0.fetch_add(1, Ordering::Relaxed) == 1 {
                    // The post-approval file policy check runs after capacity
                    // admission but before the blocking worker is queued.
                    assert_eq!("read_file", action.tool.name);
                    std::thread::sleep(Duration::from_millis(BUDGET_MS + 30));
                }
                return Ok(AuthorizationDecision::Defer);
            }
            Ok(AuthorizationDecision::Allow)
        }
    }

    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("log.txt"), "needle").unwrap();
    let mut options = options(
        &work,
        &data,
        r#"
        const file = await tools.read_file({path:"log.txt"});
        await tools.save_value({name:"log",value:file.raw_text});
        const page = await tools.read_output({name:"log",limit:6});
        const found = await tools.search_output({name:"log",text:"needle"});
        return [page.segments[0].text, found.matches.length];
    "#,
    );
    let gate = Arc::new(ReviewReads::default());
    options.authorizer = gate.clone();
    let budget = std::num::NonZeroU64::new(BUDGET_MS).unwrap();
    options.limits.workspace_io.queue_timeout_ms = budget;
    options.limits.workspace_io.output_timeout_ms = budget;
    let session = start(options).await;
    for tool in ["read_file", "read_output", "search_output"] {
        let request = until(|| session.pending_approvals().pop()).await.request;
        assert_eq!(tool, request.tool);
        tokio::time::sleep(Duration::from_millis(budget.get() + 30)).await;
        session
            .reply_permission(&format!("approve-{tool}"), "main", &request.id, true)
            .unwrap();
    }
    let facts = until(|| script_facts(&session)).await;
    assert_eq!(json!(["needle", 1]), facts.value);
    assert_eq!(6, gate.0.load(Ordering::Relaxed));
    session.close().await.unwrap();
}

#[tokio::test]
async fn script_search_obeys_the_sessions_native_scan_budget() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("fixture.txt"), "needle\n".repeat(32)).unwrap();
    let mut options = options(
        &work,
        &data,
        "const r = await tools.search_text({pattern:'needle'}); return r.scan_complete;",
    );
    options.limits.workspace_io.scan_bytes = 8;

    let session = start(options).await;
    let facts = until(|| script_facts(&session)).await;
    assert_eq!(facts.value, json!(false));
    session.close().await.unwrap();
}

#[tokio::test]
async fn script_totals_include_files_after_the_first_page_and_rows_after_the_snapshot_limit() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("a.txt"), "3\n4\n80\n").unwrap();
    std::fs::write(work.path().join("b.txt"), "5\n").unwrap();
    let mut options = options(
        &work,
        &data,
        r#"
let total = 0;
const streamed = [];
let page = await tools.find_files({pattern:"*.txt",limit:1});
while (true) {
    if (!page.scan_complete) throw new Error("incomplete listing");
    for (const path of page.paths) {
        let file;
        try {
            file = await tools.read_file({path});
        } catch (error) {
            if (!/stream:\s*true/.test(error.message)) throw error;
            file = await tools.read_file({path,stream:true});
            streamed.push(path);
        }
        for await (const line of file.lines()) total += Number(line);
    }
    if (!page.has_more) break;
    page = await tools.find_files({pattern:"*.txt",limit:1,after:page.next_after});
}
return {total,streamed};
"#,
    );
    options.limits.workspace_script.file_bytes = 4;
    let session = start(options).await;
    let facts = until(|| script_facts(&session)).await;
    assert_eq!(json!({"total":92,"streamed":["a.txt"]}), facts.value);
    session.close().await.unwrap();
}

#[tokio::test]
async fn script_oversized_line_fails_instead_of_ending_pagination() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("data.txt"), "12345678\nend\n").unwrap();
    let mut options = options(
        &work,
        &data,
        r#"
const path = "data.txt";
try {
    await tools.read_file({path, start_line:1});
    throw new Error("expected an oversized line error");
} catch (error) {
    if (error.status !== "error" || !error.message.includes("stream:true") ||
        !error.message.includes("start_line=2")) throw error;
}
const rest = await tools.read_file({path, start_line:2});
const lines = [];
for await (const line of (await tools.read_file({path, stream:true})).lines()) lines.push(line);
return [rest.raw_text, rest.has_more, lines];
"#,
    );
    options.limits.workspace_script.file_bytes = 6;
    let session = start(options).await;
    let facts = until(|| script_facts(&session)).await;
    assert_eq!(json!(["end\n", false, ["12345678", "end"]]), facts.value);
    assert_eq!(WorkspaceScriptActionStatus::Error, facts.actions[0].status);
    session.close().await.unwrap();
}

#[tokio::test]
async fn script_streams_large_files_without_retaining_text_or_granting_edit_evidence() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let row = format!("3\t{}\r\n", "private-stream-row".repeat(1024));
    let source = row.repeat(256) + "5\tlast";
    assert!(source.len() > 4 * 1024 * 1024);
    std::fs::write(work.path().join("large.txt"), source).unwrap();
    std::fs::write(work.path().join("small.txt"), "old").unwrap();
    let code = r#"
        const file = await tools.read_file({path:"large.txt",stream:true});
        let count = 0, sum = 0;
        for await (const line of file.lines()) {
            count++;
            sum += parseInt(line, 10);
        }
        const small = await tools.read_file({path:"small.txt",stream:true});
        await small.text();
        try {
            await tools.write_file({path:"small.txt",content:"new"});
        } catch (error) {
            return [count, sum, error.reason_code];
        }
        throw new Error("a streamed read granted overwrite permission");
    "#;
    let (requests, mut received) = mpsc::unbounded_channel();
    let mut options = SessionOptions::new(work.path(), data.path(), common::test_config());
    options.model_adapter = Some(Arc::new(FileToolModel {
        requests: Some(requests),
        ..FileToolModel::new([vec![("script", "run_js", json!({"code":code}))], vec![]])
    }));
    let session = start(options).await;
    completed_turns(&session, 1).await;
    let facts = script_facts(&session).unwrap();
    assert_eq!(json!([257, 773, "snapshot_required"]), facts.value);
    assert!(facts.output_ref.is_none());
    assert!(
        !serde_json::to_string(&facts)
            .unwrap()
            .contains("private-stream-row")
    );
    let _first = received.try_recv().unwrap();
    let next = received.try_recv().unwrap();
    assert!(!next.body.to_string().contains("private-stream-row"));
    assert_eq!(
        "old",
        std::fs::read_to_string(work.path().join("small.txt")).unwrap()
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn script_streams_reauthorize_the_prepared_path_and_stop_on_denied_pages() {
    #[derive(Debug, Default)]
    struct FirstPageOnly(Mutex<Vec<Value>>);

    impl ToolAuthorizer for FirstPageOnly {
        fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
            if action.tool.name == "read_file" {
                self.0.lock().unwrap().push(action.args.clone());
                if action.args.get("byte_offset").is_some() {
                    return Ok(AuthorizationDecision::Deny);
                }
            }
            Ok(AuthorizationDecision::Allow)
        }
    }

    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join(".env"), "protected").unwrap();
    std::fs::write(work.path().join("data.txt"), "first\nsecond").unwrap();
    let mut options = options(
        &work,
        &data,
        r#"
        const blocked = await tools.read_file({path:".env",stream:true}).catch(error => error.status);
        const file = await tools.read_file({path:"./data.txt",stream:true});
        const lines = [];
        try {
            for await (const line of file.lines()) lines.push(line);
        } catch {
            return [blocked, lines];
        }
        throw new Error("reader did not reject the missing page");
        "#,
    );
    let gate = Arc::new(FirstPageOnly::default());
    options.authorizer = gate.clone();
    options.limits.workspace_script.file_bytes = 6;
    let session = start(options).await;
    let facts = until(|| script_facts(&session)).await;
    assert_eq!(json!(["blocked", ["first"]]), facts.value);
    let reads = gate.0.lock().unwrap().clone();
    assert_eq!(2, reads.len());
    assert_eq!(json!({"path":"data.txt","stream":true}), reads[0]);
    assert_eq!("data.txt", reads[1]["path"]);
    assert_eq!(6, reads[1]["byte_offset"]);
    assert!(reads[1]["stream_version"].is_string());
    assert_eq!(
        WorkspaceScriptActionStatus::Blocked,
        facts.actions.last().unwrap().status
    );
    session.close().await.unwrap();
}

fn script_facts(session: &Session) -> Option<WorkspaceScriptFacts> {
    session
        .events(0, 256)
        .unwrap()
        .into_iter()
        .find_map(|event| match event.payload {
            EventPayload::ToolResult {
                tool_call_id,
                structured: Some(value),
                ..
            } if tool_call_id == "script" && value["kind"] == "job" => {
                let job = session
                    .job("main", value["job_id"].as_str().unwrap())
                    .unwrap();
                job.result
                    .and_then(|result| result.structured)
                    .map(|facts| WorkspaceScriptFacts::from_structured(&facts).unwrap())
            }
            EventPayload::ToolResult {
                tool_call_id,
                structured: Some(value),
                summary,
                ..
            } if tool_call_id == "script" => Some(
                WorkspaceScriptFacts::from_structured(&value).unwrap_or_else(|err| {
                    panic!("could not decode SDK result ({summary}): {err}: {value}")
                }),
            ),
            _ => None,
        })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn script_checks_final_authority_and_keeps_host_outcomes_after_js_returns() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let session = start(options(
        &work,
        &data,
        r#"
const one = await tools.write_file({path:"docs/guide/allowed.txt",content:"before"});
const denied = await tools.write_file({path:"unused/../denied/nested/forbidden.txt",content:"denied"})
    .catch(error => error.status);
const read = await tools.read_file({path:"docs/guide/allowed.txt"});
await tools.edit_file({path:"docs/guide/allowed.txt",old_text:read.raw_text,new_text:"after"});
return {denied, written:one.bytes_written};
"#,
    ))
    .await;
    let facts = until(|| script_facts(&session)).await;
    assert_eq!(json!({"denied":"blocked","written":6}), facts.value);
    assert!(
        facts
            .actions
            .iter()
            .any(|action| action.tool == WorkspaceScriptOperation::WriteFile
                && action.status == WorkspaceScriptActionStatus::Blocked)
    );
    assert_eq!(
        "after",
        std::fs::read_to_string(work.path().join("docs/guide/allowed.txt")).unwrap()
    );
    assert!(!work.path().join("denied").exists());
    assert!(!work.path().join("unused").exists());
    session.close().await.unwrap();
}

#[tokio::test]
async fn undefined_file_versions_fail_before_authorization_but_omission_can_be_approved() {
    #[derive(Debug, Default)]
    struct ReviewMutations(Mutex<Vec<Value>>);

    impl ToolAuthorizer for ReviewMutations {
        fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
            match action.tool.name.as_str() {
                "write_file" | "edit_file" | "remove_file" => {
                    self.0.lock().unwrap().push(action.args.clone());
                    Ok(AuthorizationDecision::Defer)
                }
                _ => Ok(AuthorizationDecision::Allow),
            }
        }
    }

    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let path = work.path().join("approval.txt");
    std::fs::write(&path, "before").unwrap();
    let mut options = options(
        &work,
        &data,
        r#"
const path = "approval.txt";
await tools.read_file({path});
const rejected = [];
for (const [tool, args] of [
    ["write_file", {content:"unexpected"}],
    ["edit_file", {old_text:"before",new_text:"unexpected"}],
    ["remove_file", {}],
]) {
    try {
        await tools[tool]({path,...args,expected_version:undefined});
    } catch (error) {
        if (!(error instanceof Error) || !error.message.includes("expected_version")) throw error;
        rejected.push([error.tool,error.status]);
    }
}
const edit = await tools.edit_file({path,old_text:"before",new_text:"approved"});
return {rejected, replacements:edit.replacement_count};
"#,
    );
    let gate = Arc::new(ReviewMutations::default());
    options.authorizer = gate.clone();
    let session = start(options).await;
    let request = until(|| session.pending_approvals().pop()).await.request;
    let expected = json!({"path":"approval.txt","old_text":"before","new_text":"approved"});
    assert_eq!("edit_file", request.tool);
    assert_eq!(Some(&expected), request.arguments.as_ref());
    assert_eq!(gate.0.lock().unwrap().as_slice(), [expected]);
    assert_eq!("before", std::fs::read_to_string(&path).unwrap());
    session
        .reply_permission("allow", "main", &request.id, true)
        .unwrap();
    let facts = until(|| script_facts(&session)).await;
    assert_eq!(
        json!({
            "rejected":[["write_file","error"],["edit_file","error"],["remove_file","error"]],
            "replacements":1
        }),
        facts.value
    );
    assert_eq!(2, facts.actions.len());
    assert_eq!(WorkspaceScriptOperation::ReadFile, facts.actions[0].tool);
    assert_eq!(WorkspaceScriptOperation::EditFile, facts.actions[1].tool);
    let dispatched = session
        .events(0, 256)
        .unwrap()
        .iter()
        .filter_map(|event| WorkspaceActionReceipt::from_event(event).unwrap())
        .filter(|action| action.status == WorkspaceActionState::Dispatched)
        .map(|action| action.tool)
        .collect::<Vec<_>>();
    assert_eq!(dispatched, [WorkspaceScriptOperation::EditFile]);
    assert_eq!("approved", std::fs::read_to_string(&path).unwrap());
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_after_twelve_writes_preserves_exact_receipts_on_reopen() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let options = options(
        &work,
        &data,
        r#"
for (let i=1; i<=40; i++) {
  await tools.write_file({path:`part-${i}`,content:String(i)});
  if (i === 12) while(true) {}
}
"#,
    );
    let host = options.workspace_host.clone();
    let session = start(options.clone()).await;
    let id = session.id().to_owned();
    until(|| work.path().join("part-12").exists().then_some(())).await;
    session.cancel("main").await.unwrap();
    assert_eq!(0, host.metrics().active_workers);
    session.close().await.unwrap();
    let mut options = options;
    options.session_id = Some(id);
    let session = Session::open(options).await.unwrap();
    let mut writes = Vec::new();
    for event in session.events(0, 256).unwrap() {
        if let Some(fact) = WorkspaceActionReceipt::from_event(&event).unwrap() {
            if fact.tool == WorkspaceScriptOperation::WriteFile
                && fact.status == WorkspaceActionState::Ok
            {
                assert!(fact.facts.content_hash_after.is_some());
                writes.push(fact.target.unwrap());
            }
        }
    }
    assert_eq!(
        (1..=12).map(|i| format!("part-{i}")).collect::<Vec<_>>(),
        writes
    );
    assert_eq!(
        12,
        std::fs::read_dir(work.path())
            .unwrap()
            .filter_map(|item| item.ok())
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("part-"))
            .count()
    );
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deferred_script_resumes_the_same_worker_and_revalidates_the_write() {
    for stale in [false, true] {
        let work = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        std::fs::write(work.path().join("approval.txt"), "before").unwrap();
        let options = options(
            &work,
            &data,
            r#"
await tools.write_file({path:"prefix",content:"once"});
await tools.read_file({path:"approval.txt"});
try {
  await tools.edit_file({path:"approval.txt", old_text:"before",new_text:"approved"});
} catch (error) {
  return error.status;
}
await tools.write_file({path:"after-approval",content:"continued"});
return "continued";
"#,
        );
        let host = options.workspace_host.clone();
        let session = start(options).await;
        let request = until(|| session.pending_approvals().pop()).await.request;
        assert_eq!("edit_file", request.tool);
        assert_eq!(1, host.metrics().active_workers);
        assert!(!work.path().join("after-approval").exists());
        if stale {
            std::fs::write(work.path().join("approval.txt"), "external").unwrap();
        }
        let receipt = session
            .reply_permission("allow", "main", &request.id, true)
            .unwrap();
        assert_eq!(
            receipt,
            session
                .reply_permission("allow", "main", &request.id, true)
                .unwrap()
        );
        let facts = until(|| script_facts(&session)).await;
        assert_eq!(1, host.metrics().started_workers);
        assert_eq!(facts.value, if stale { "error" } else { "continued" });
        assert_eq!(
            if stale { "external" } else { "approved" },
            std::fs::read_to_string(work.path().join("approval.txt")).unwrap()
        );
        assert_eq!(work.path().join("after-approval").exists(), !stale);
        assert_eq!(completed_prefix_writes(&session), 1);
        session.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_a_script_approval_retains_completed_actions_after_reopen() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("approval.txt"), "before").unwrap();
    let mut options = options(
        &work,
        &data,
        r#"
await tools.write_file({path:"prefix",content:"done"});
await tools.read_file({path:"approval.txt"});
await tools.edit_file({path:"approval.txt",old_text:"before",new_text:"changed"});
"#,
    );
    options.session_id = Some("cancelapproval".into());
    let session = start(options.clone()).await;
    let request = until(|| session.pending_approvals().pop()).await.request;
    session.close().await.unwrap();
    let reopened = Session::open(options).await.unwrap();
    assert!(reopened.pending_approvals().is_empty());
    assert!(matches!(
        reopened.reply_permission("stale", "main", &request.id, true),
        Err(kuku::Error::PermissionRequestNotPending(_))
    ));
    assert_eq!(
        std::fs::read_to_string(work.path().join("approval.txt")).unwrap(),
        "before"
    );
    assert_eq!(completed_prefix_writes(&reopened), 1);
    reopened.close().await.unwrap();
}

fn completed_prefix_writes(session: &Session) -> usize {
    session
        .events(0, 256)
        .unwrap()
        .iter()
        .filter(|event| {
            matches!(&event.payload,
            EventPayload::Unknown(value) if value["kind"] == "workspace.action"
                && value["target"] == "prefix" && value["status"] == "ok")
        })
        .count()
}

#[tokio::test]
async fn stopped_execution_rejects_approval_before_its_worker_observes_cancellation() {
    use std::future::{Future, poll_fn};
    use std::task::Poll;

    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("approval.txt"), "before").unwrap();
    let session = start(options(
        &work,
        &data,
        r#"
await tools.read_file({path:"approval.txt"});
await tools.edit_file({path:"approval.txt",old_text:"before",new_text:"changed"});
"#,
    ))
    .await;
    let request = until(|| session.pending_approvals().pop()).await.request;
    let mut stop = std::pin::pin!(session.cancel("main"));
    poll_fn(|context| {
        assert!(stop.as_mut().poll(context).is_pending());
        Poll::Ready(())
    })
    .await;
    assert_eq!(AgentStatus::Stopped, session.agent("main").unwrap().status);
    assert!(matches!(
        session.reply_permission("approve-after-stop", "main", &request.id, true),
        Err(kuku::Error::PermissionRequestNotPending(_))
    ));
    stop.await.unwrap();
    assert_eq!(
        "before",
        std::fs::read_to_string(work.path().join("approval.txt")).unwrap()
    );
    session.close().await.unwrap();
}

#[derive(Debug)]
struct SteerGate {
    reached: std::sync::atomic::AtomicBool,
    resume: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl ToolAuthorizer for SteerGate {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        if action.tool.name == "write_file" && action.args["path"] == "part-13" {
            self.reached
                .store(true, std::sync::atomic::Ordering::Release);
            self.resume
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
        }
        Ok(AuthorizationDecision::Allow)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn next_step_input_stops_further_file_writes_at_dispatch_boundary() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (release, resume) = std::sync::mpsc::channel();
    let gate = Arc::new(SteerGate {
        reached: std::sync::atomic::AtomicBool::new(false),
        resume: std::sync::Mutex::new(resume),
    });
    let mut options = options(
        &work,
        &data,
        r#"
for (let i=1;i<=40;i++) await tools.write_file({path:`part-${i}`,content:String(i)});
"#,
    );
    options.authorizer = gate.clone();
    let session = start(options).await;
    until(|| {
        gate.reached
            .load(std::sync::atomic::Ordering::Acquire)
            .then_some(())
    })
    .await;
    session
        .send(Input::new(
            "change",
            "main",
            "Stop writing. Report what has already been saved.",
        ))
        .unwrap();
    release.send(()).unwrap();
    let facts = until(|| script_facts(&session)).await;
    assert_eq!(
        12,
        facts
            .actions
            .iter()
            .filter(|action| action.tool == WorkspaceScriptOperation::WriteFile
                && action.status == WorkspaceScriptActionStatus::Ok)
            .count()
    );
    assert!(work.path().join("part-12").is_file());
    assert!(!work.path().join("part-13").exists());
    let dispatched: Vec<_> = session
        .events(0, 256)
        .unwrap()
        .iter()
        .filter_map(|event| WorkspaceActionReceipt::from_event(event).unwrap())
        .filter(|action| {
            action.tool == WorkspaceScriptOperation::WriteFile
                && action.status == WorkspaceActionState::Dispatched
        })
        .collect();
    assert_eq!(12, dispatched.len(), "{dispatched:?}");
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn script_output_readers_reject_search_arguments_before_returning_bytes() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let session = start(options(
        &work,
        &data,
        r#"
await tools.save_value({name:"log",value:"retained evidence"});
const errors = [];
for (const range of [{}, {offset:0}, {limit:1}]) {
    try {
        await tools.read_output({name:"log",search:"absent",...range});
    } catch (error) {
        errors.push(error);
    }
}
return errors;
"#,
    ))
    .await;
    let facts = until(|| script_facts(&session)).await;
    let errors = facts.value.as_array().unwrap();
    assert_eq!(3, errors.len());
    for error in errors {
        assert_eq!("error", error["status"]);
        assert_eq!("read_output", error["tool"]);
        assert!(
            error["message"].as_str().unwrap().contains("search_output"),
            "{error}"
        );
    }
    assert_eq!(WorkspaceScriptActionStatus::Ok, facts.actions[0].status);
    assert_eq!(4, facts.actions.len());
    for action in &facts.actions[1..] {
        assert_eq!(WorkspaceScriptOperation::ReadOutput, action.tool);
        assert_eq!(WorkspaceScriptActionStatus::Error, action.status);
        assert!(action.result.get("output_id").is_none());
    }
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn derived_output_is_streamed_and_abandoned_drafts_release_their_storage() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut options = options(
        &work,
        &data,
        r#"
const original = (await tools.create_output({})).id;
await tools.append_output({id:original, text:"line 甲\nline 乙\n"});
await tools.finish_output({id:original});
const output = (await tools.create_output({})).id;
const source = await tools.read_output({id:original});
for await (const {text} of source.line_records()) {
  await tools.append_output({id:output, text:text.toUpperCase()+"\n"});
}
const saved = await tools.finish_output({id:output});
await tools.save_value({name:"upper",output_id:saved.output_ref.id});
await tools.list_values({});
const upper = await tools.read_output({name:"upper"});
let bytes = 0;
for await (const page of upper.chunks()) bytes += page.next_offset - page.offset;
const draft = (await tools.create_output({})).id;
await tools.append_output({id:draft, text:"x".repeat(32768)});
return {original, saved:saved.output_ref.id, bytes, draft};
"#,
    );
    options.limits.max_output_bytes = 96 * 1024;
    options.limits.max_retained_output_bytes = 196 * 1024;
    let session = start(options).await;
    let facts = until(|| script_facts(&session)).await;
    let content = |name: &str| {
        let id = facts.value[name].as_str().unwrap();
        session
            .read_agent_output("main", id, &kuku::OutputRead::default())
            .unwrap()
            .segments
            .into_iter()
            .map(|segment| segment.text)
            .collect::<String>()
    };
    assert_eq!("line 甲\nline 乙\n", content("original"));
    assert_eq!("LINE 甲\nLINE 乙\n", content("saved"));
    assert_eq!("LINE 甲\nLINE 乙\n".len(), facts.value["bytes"]);
    assert_eq!(
        session.named_value("main", "upper").unwrap().reference.id,
        facts.value["saved"].as_str().unwrap()
    );
    let draft = facts.value["draft"].as_str().unwrap();
    assert!(
        session
            .read_agent_output("main", draft, &kuku::OutputRead::default())
            .is_err()
    );
    assert_eq!(
        2,
        std::fs::read_dir(session.events_path().parent().unwrap().join("outputs"))
            .unwrap()
            .count()
    );
    session.close().await.unwrap();
}

#[derive(Debug, Default)]
struct DraftGate {
    creations: AtomicUsize,
    finishes: AtomicUsize,
}

impl ToolAuthorizer for DraftGate {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        let decision = match action.tool.name.as_str() {
            "create_output" if self.creations.fetch_add(1, Ordering::Relaxed) == 1 => {
                AuthorizationDecision::Defer
            }
            "finish_output" if self.finishes.fetch_add(1, Ordering::Relaxed) == 1 => {
                AuthorizationDecision::Defer
            }
            "append_output" if action.args["text"] == "deferred" => AuthorizationDecision::Defer,
            "append_output" if action.args["text"] == "denied" => AuthorizationDecision::Deny,
            _ => AuthorizationDecision::Allow,
        };
        Ok(decision)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn denied_draft_operations_leave_already_published_output_intact() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut options = options(
        &work,
        &data,
        r#"
const base = (await tools.create_output({})).id;
await tools.append_output({id:base,text:"previously published"});
await tools.finish_output({id:base});
const denied = [];
const record = error => denied.push([error.tool, error.status]);
await tools.create_output({}).catch(record);
const id = (await tools.create_output({})).id;
await tools.append_output({id,text:"deferred"}).catch(record);
await tools.append_output({id,text:"denied"}).catch(record);
await tools.append_output({id,text:"allowed"});
await tools.finish_output({id}).catch(record);
const published = await tools.finish_output({id});
return {base, id:published.output_ref.id, denied};
"#,
    );
    options.authorizer = Arc::new(DraftGate::default());
    let session = start(options).await;
    for (index, tool) in ["create_output", "append_output", "finish_output"]
        .into_iter()
        .enumerate()
    {
        let request = until(|| session.pending_approvals().pop()).await.request;
        assert_eq!(tool, request.tool);
        session
            .reply_permission(&format!("deny-{index}"), "main", &request.id, false)
            .unwrap();
    }
    let facts = until(|| script_facts(&session)).await;
    assert_eq!(
        json!([
            ["create_output", "blocked"],
            ["append_output", "blocked"],
            ["append_output", "blocked"],
            ["finish_output", "blocked"]
        ]),
        facts.value["denied"]
    );
    for (field, expected) in [("base", "previously published"), ("id", "allowed")] {
        let id = facts.value[field].as_str().unwrap();
        let text = session
            .read_agent_output("main", id, &kuku::OutputRead::default())
            .unwrap()
            .segments
            .into_iter()
            .map(|segment| segment.text)
            .collect::<String>();
        assert_eq!(expected, text);
    }
    let events = session.events(0, 256).unwrap();
    let actions = events
        .iter()
        .filter_map(|event| WorkspaceActionReceipt::from_event(event).unwrap())
        .collect::<Vec<_>>();
    let blocked = actions
        .iter()
        .filter(|action| action.status == WorkspaceActionState::Blocked)
        .collect::<Vec<_>>();
    assert_eq!(4, blocked.len());
    for action in blocked {
        assert!(
            !actions
                .iter()
                .any(|candidate| candidate.action_id == action.action_id
                    && candidate.status == WorkspaceActionState::Dispatched)
        );
    }
    session.close().await.unwrap();
    let events = session.events(0, 256).unwrap();
    assert_eq!(
        1,
        events
            .iter()
            .filter(|event| matches!(&event.payload,
                EventPayload::ToolCall { tool_call_id, .. } if tool_call_id == "script"
            ))
            .count()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reusing_a_tool_call_id_in_the_next_model_step_cannot_redispatch_the_old_action() {
    const CODE: &str = r#"return await tools.write_file({path:"original",content:"once"});"#;
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut options = options(&work, &data, CODE);
    options.model_adapter = Some(Arc::new(ScriptModel {
        code: CODE,
        repeated_id_code: Some(
            r#"return await tools.write_file({path:"replacement",content:"invalid call"});"#,
        ),
    }));
    let host = options.workspace_host.clone();
    let session = start(options).await;
    let agent = until(|| {
        let agent = session.agent("main").unwrap();
        (agent.status != AgentStatus::Running).then_some(agent)
    })
    .await;
    assert_eq!(AgentStatus::Interrupted, agent.status);
    assert!(
        agent
            .last_error
            .unwrap()
            .contains("The model reused a tool call ID.")
    );
    assert_eq!(1, host.metrics().started_workers);
    assert_eq!(
        "once",
        std::fs::read_to_string(work.path().join("original")).unwrap()
    );
    assert!(!work.path().join("replacement").exists());

    let events = session.events(0, 256).unwrap();
    let calls = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ToolCall {
                tool_call_id,
                request_id,
                ..
            } if tool_call_id == "script" => Some(request_id.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(vec!["req_1"], calls);
    let mutations = events
        .iter()
        .filter_map(|event| WorkspaceActionReceipt::from_event(event).unwrap())
        .filter(|event| {
            event.tool == WorkspaceScriptOperation::WriteFile
                && event.status == WorkspaceActionState::Dispatched
        })
        .collect::<Vec<_>>();
    assert_eq!(1, mutations.len());
    session.close().await.unwrap();
}

type FileCall = (&'static str, &'static str, Value);

#[derive(Debug)]
struct FileToolModel {
    steps: Mutex<VecDeque<Vec<FileCall>>>,
    requests: Option<mpsc::UnboundedSender<ModelRequest>>,
}

impl FileToolModel {
    fn new(steps: impl Into<VecDeque<Vec<FileCall>>>) -> Self {
        Self {
            steps: Mutex::new(steps.into()),
            requests: None,
        }
    }
}

impl ModelAdapter for FileToolModel {
    fn stream(&self, request: ModelRequest) -> AdapterFuture<'_, ModelStream> {
        Box::pin(async move {
            if let Some(requests) = &self.requests {
                requests.send(request).unwrap();
            }
            let step = self
                .steps
                .lock()
                .unwrap()
                .pop_front()
                .expect("fixture model step");
            let mut events = vec![ModelEvent::StreamStart {
                request_id: "file-test".into(),
            }];
            if step.is_empty() {
                events.extend([
                    ModelEvent::TextDelta {
                        text: "done".into(),
                    },
                    ModelEvent::StopReason {
                        reason: ModelStopReason::EndTurn,
                    },
                ]);
            } else {
                for (index, (id, name, args)) in step.into_iter().enumerate() {
                    let index = index as u64;
                    events.extend([
                        ModelEvent::ToolCallStart {
                            index,
                            id: id.into(),
                            name: name.into(),
                        },
                        ModelEvent::ToolCallArgDelta {
                            index,
                            fragment: args.to_string(),
                        },
                        ModelEvent::ToolCallStop { index },
                    ]);
                }
                events.push(ModelEvent::StopReason {
                    reason: ModelStopReason::ToolUse,
                });
            }
            events.push(ModelEvent::StreamEnd);
            Ok(Box::pin(tokio_stream::iter(events.into_iter().map(Ok))) as ModelStream)
        })
    }
}

fn file_tool_options(
    work: &tempfile::TempDir,
    data: &tempfile::TempDir,
    steps: Vec<Vec<FileCall>>,
) -> SessionOptions {
    let mut options = SessionOptions::new(work.path(), data.path(), common::test_config());
    options.model_adapter = Some(Arc::new(FileToolModel::new(steps)));
    options
}

fn write_owned(id: &'static str, content: &str) -> FileCall {
    (
        id,
        "write_file",
        json!({"path":"owned.txt","content":content}),
    )
}

fn edit_owned(id: &'static str, old_text: &str, new_text: &str) -> FileCall {
    (
        id,
        "edit_file",
        json!({"path":"owned.txt","old_text":old_text,"new_text":new_text}),
    )
}

async fn completed_turns(session: &Session, count: usize) {
    until(|| {
        (session
            .events(0, 256)
            .unwrap()
            .iter()
            .filter(|event| event.payload.completed_turn().is_some())
            .count()
            == count)
            .then_some(())
    })
    .await;
}

fn result_for(session: &Session, id: &str) -> (String, Value) {
    session
        .events(0, 256)
        .unwrap()
        .into_iter()
        .find_map(|event| match event.payload {
            EventPayload::ToolResult {
                tool_call_id,
                status,
                structured: Some(data),
                ..
            } if tool_call_id == id => Some((status, data)),
            _ => None,
        })
        .expect("tool result")
}

fn admitted_output<'a>(request: &'a ModelRequest, id: &str) -> &'a str {
    let block = request.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .find(|block| block["type"] == "tool_result" && block["tool_use_id"] == id)
        .expect("tool output sent to the model");
    assert_eq!(false, block["is_error"]);
    block["content"].as_str().unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn native_missing_target_uses_the_symlink_parent_for_authorization_and_creation() {
    #[derive(Debug, Default)]
    struct ReviewPaths(Mutex<Vec<Value>>);
    impl ToolAuthorizer for ReviewPaths {
        fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
            if matches!(action.tool.name.as_str(), "stat_file" | "write_file") {
                self.0.lock().unwrap().push(action.args["path"].clone());
            }
            Ok(AuthorizationDecision::Allow)
        }
    }

    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(work.path().join("deep/sub")).unwrap();
    std::os::unix::fs::symlink("deep/sub", work.path().join("alias")).unwrap();
    let root = work.path().join("note.txt");
    std::fs::write(&root, "keep").unwrap();
    let request = "alias/../note.txt";
    let mut options = file_tool_options(
        &work,
        &data,
        vec![
            vec![("read-root", "read_file", json!({"path":"note.txt"}))],
            vec![("before", "stat_file", json!({"path":request}))],
            vec![(
                "create",
                "write_file",
                json!({"path":request,"content":"new"}),
            )],
            vec![("after", "stat_file", json!({"path":request}))],
            vec![],
        ],
    );
    let gate = Arc::new(ReviewPaths::default());
    options.authorizer = gate.clone();
    let session = start(options).await;
    completed_turns(&session, 1).await;
    assert_eq!("ok", result_for(&session, "read-root").0);
    assert_eq!("missing", result_for(&session, "before").1["entry_kind"]);
    let (status, created) = result_for(&session, "create");
    assert_eq!("ok", status);
    assert_eq!(true, created["created"]);
    assert_eq!("file", result_for(&session, "after").1["entry_kind"]);
    assert_eq!(*gate.0.lock().unwrap(), vec![json!("deep/note.txt"); 3]);
    assert_eq!("keep", std::fs::read_to_string(root).unwrap());
    assert_eq!(
        "new",
        std::fs::read_to_string(work.path().join(request)).unwrap()
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn protected_targets_are_blocked_before_authorization_on_both_routes() {
    #[derive(Debug)]
    struct ContainerOnly;
    impl ToolAuthorizer for ContainerOnly {
        fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
            assert_eq!("run_js", action.tool.name);
            Ok(AuthorizationDecision::Allow)
        }
    }

    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let args = json!({"path":data.path().join("memory.md"),"content":"forbidden"});
    let code = format!("return await tools.write_file({args}).catch(error => error.status);");
    let mut options = file_tool_options(
        &work,
        &data,
        vec![
            vec![
                ("direct", "write_file", args),
                ("script", "run_js", json!({"code":code})),
            ],
            vec![],
        ],
    );
    options.authorizer = Arc::new(ContainerOnly);
    let session = start(options).await;
    completed_turns(&session, 1).await;
    assert_eq!("blocked", result_for(&session, "direct").0);
    assert_eq!("blocked", script_facts(&session).unwrap().value);
    assert!(!data.path().join("memory.md").exists());
    session.close().await.unwrap();
}

#[tokio::test]
async fn output_quota_prevents_both_command_dispatches_before_a_receipt() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let args = common::shell_args("echo started > unexpected.txt");
    let code = format!("return await tools.run_command({args}).catch(error => error.status);");
    let mut options = file_tool_options(
        &work,
        &data,
        vec![
            vec![(
                "pin",
                "save_value",
                json!({"name":"keep","value":"retained"}),
            )],
            vec![
                ("direct", "run_command", args),
                ("script", "run_js", json!({"code":code})),
            ],
            vec![],
        ],
    );
    // One small named value fits, leaving less than a second capture header.
    options.limits.max_retained_output_bytes = 6144;
    let session = start(options).await;
    completed_turns(&session, 1).await;
    assert_eq!("ok", result_for(&session, "pin").0);
    assert_eq!("error", result_for(&session, "direct").0);
    let facts = script_facts(&session).unwrap();
    assert_eq!("error", facts.value);
    assert_eq!(
        "output reservation failed before dispatch",
        facts.actions[0].summary
    );
    for event in session.events(0, 256).unwrap() {
        if let EventPayload::Unknown(value) = &event.payload {
            assert!(
                !(value["kind"] == "runtime.tool_dispatched" && value["tool_call_id"] == "direct")
            );
        }
        if let Some(receipt) = WorkspaceActionReceipt::from_event(&event).unwrap() {
            assert_ne!(WorkspaceActionState::Dispatched, receipt.status);
        }
    }
    assert!(!work.path().join("unexpected.txt").exists());
    session.close().await.unwrap();
}

#[tokio::test]
async fn direct_file_read_uses_a_larger_model_page_without_expanding_search() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let text = "x".repeat(80);
    let mut source = String::new();
    for n in 1..=400 {
        use std::fmt::Write;
        writeln!(source, "needle-{n:03}: {text}").unwrap();
    }
    std::fs::write(work.path().join("fixture.txt"), source).unwrap();

    let (requests, mut received) = mpsc::unbounded_channel();
    let mut options = SessionOptions::new(work.path(), data.path(), common::test_config());
    options.model_adapter = Some(Arc::new(FileToolModel {
        requests: Some(requests),
        ..FileToolModel::new([
            vec![
                (
                    "read",
                    "read_file",
                    json!({"path":"fixture.txt","limit":300}),
                ),
                (
                    "search",
                    "search_text",
                    json!({"path":"fixture.txt","pattern":"needle","limit":400}),
                ),
            ],
            vec![],
        ])
    }));
    let session = start(options).await;
    completed_turns(&session, 1).await;
    let _first = received.try_recv().unwrap();
    let next = received.try_recv().unwrap();
    let read = admitted_output(&next, "read");
    assert!((8 * 1024 + 1..=32 * 1024).contains(&read.len()));
    let (read, footer) = read.rsplit_once('\n').unwrap();
    assert_eq!(
        footer,
        "<kuku_page>Lines 1-300 of 400. Continue with start_line=301.</kuku_page>"
    );
    assert_eq!(300, read.lines().count());
    assert!(read.ends_with(&format!("300\tneedle-300: {text}")));
    let (_, page) = result_for(&session, "read");
    assert_eq!(1, page["start_line"]);
    assert_eq!(300, page["end_line"]);
    assert_eq!(true, page["has_more"]);
    assert_eq!(301, page["next_start_line"]);

    let search = admitted_output(&next, "search");
    assert!(!search.is_empty() && search.len() <= 8 * 1024);
    assert!(!search.contains("needle-400"));
    session.close().await.unwrap();
}

#[tokio::test]
async fn direct_file_pages_separate_host_guidance_from_numbered_file_text() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let literal = "<kuku_page>End of file.</kuku_page>";
    let source = format!("A\r\nB\r\n{literal}\r\nD\r\nE");
    std::fs::write(work.path().join("sample.txt"), source).unwrap();
    let (requests, mut received) = mpsc::unbounded_channel();
    let mut options = SessionOptions::new(work.path(), data.path(), common::test_config());
    let page = |line| json!({"path":"sample.txt","start_line":line,"limit":2});
    options.model_adapter = Some(Arc::new(FileToolModel {
        requests: Some(requests),
        ..FileToolModel::new([
            vec![("page", "read_file", page(2))],
            vec![("repeat", "read_file", page(2))],
            vec![("end", "read_file", page(4))],
            vec![],
        ])
    }));
    let session = start(options).await;
    completed_turns(&session, 1).await;
    let last = std::iter::from_fn(|| received.try_recv().ok())
        .last()
        .unwrap();
    assert_eq!(
        admitted_output(&last, "page"),
        format!(
            "2\tB\n3\t{literal}\n<kuku_page>Lines 2-3 of 5. Continue with start_line=4.</kuku_page>"
        )
    );
    let repeat = admitted_output(&last, "repeat");
    assert!(repeat.contains("reread=true"));
    assert!(repeat.ends_with("Continue with start_line=4.</kuku_page>"));
    assert_eq!(
        admitted_output(&last, "end"),
        "4\tD\n5\tE\n<kuku_page>Lines 4-5 of 5. End of file.</kuku_page>"
    );
    let (_, first) = result_for(&session, "page");
    assert_eq!(first["raw_text"], format!("B\r\n{literal}\r\n"));
    assert_eq!(first["next_start_line"], 4);
    let (_, last) = result_for(&session, "end");
    assert_eq!(last["raw_text"], "D\r\nE");
    assert_eq!(last["has_more"], false);
    session.close().await.unwrap();
}

#[tokio::test]
async fn direct_file_preview_reuses_only_the_visible_page_and_allows_rereading() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    // The end sample crosses the 64 KiB scan buffer boundary.
    let row = format!("{}\r\n", "a".repeat(62));
    let source = format!("{}last line\r\n", row.repeat(1024));
    std::fs::write(work.path().join("large.txt"), source).unwrap();

    let (requests, mut received) = mpsc::unbounded_channel();
    let mut options = SessionOptions::new(work.path(), data.path(), common::test_config());
    let args = json!({"path":"large.txt"});
    options.model_adapter = Some(Arc::new(FileToolModel {
        requests: Some(requests),
        ..FileToolModel::new([
            vec![("first", "read_file", args.clone())],
            vec![("repeat", "read_file", args)],
            vec![(
                "again",
                "read_file",
                json!({"path":"large.txt","reread":true}),
            )],
            vec![],
        ])
    }));
    let session = start(options).await;
    completed_turns(&session, 1).await;
    let last = std::iter::from_fn(|| received.try_recv().ok())
        .last()
        .unwrap();
    let output = |id: &str| admitted_output(&last, id);
    let first = output("first");
    assert!(first.len() <= 4096);
    assert!(first.starts_with("1\taaaaa"));
    assert!(first.contains("1025\tlast line\n<kuku_page>"));
    assert!(first.contains("1024\taaaaa"));
    assert_eq!(first, output("again"));
    assert!(output("repeat").contains("reread=true"));
    assert!(!output("repeat").contains("last line"));

    let (_, page) = result_for(&session, "first");
    assert!(page.get("context_visible").is_none());
    assert_eq!(
        page["next_start_line"],
        page["line_count"].as_u64().unwrap() + 1
    );
    assert!(!page["raw_text"].as_str().unwrap().contains("last line"));
    let (_, cached) = result_for(&session, "repeat");
    assert_eq!(cached["prior_read_event_id"], page["read_event_id"]);
    assert_eq!(cached["cached"], true);
    assert_eq!(result_for(&session, "again").1["cached"], false);
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_writer_can_overwrite_after_reopen_and_edit_its_new_version() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let session = start(file_tool_options(
        &work,
        &data,
        vec![vec![write_owned("seed", "first")], vec![]],
    ))
    .await;
    completed_turns(&session, 1).await;
    let id = session.id().to_owned();
    session.close().await.unwrap();

    let prefix_lines = 12_000;
    let prefix = "prefix\n".repeat(prefix_lines);
    let mut options = file_tool_options(
        &work,
        &data,
        vec![
            vec![write_owned(
                "rewrite",
                &format!("{prefix}full second version"),
            )],
            vec![edit_owned("edit", "second", "third")],
            vec![edit_owned("follow-up-edit", "third", "fourth")],
            vec![(
                "read",
                "read_file",
                json!({"path":"owned.txt", "start_line":prefix_lines + 1}),
            )],
            vec![],
        ],
    );
    options.session_id = Some(id);
    let reopened = Session::open(options).await.unwrap();
    reopened
        .send(Input::new("second-input", "main", "update the file"))
        .unwrap();
    completed_turns(&reopened, 2).await;
    let (status, write_facts) = result_for(&reopened, "rewrite");
    assert_eq!("ok", status);
    assert_eq!(true, write_facts["raw_text_after_truncated"]);
    assert_eq!("ok", result_for(&reopened, "edit").0);
    assert_eq!("ok", result_for(&reopened, "follow-up-edit").0);
    let (_, read_facts) = result_for(&reopened, "read");
    assert_eq!(false, read_facts["cached"]);
    assert_eq!("full fourth version", read_facts["raw_text"]);
    assert_eq!(
        format!("{prefix}full fourth version"),
        std::fs::read_to_string(work.path().join("owned.txt")).unwrap()
    );
    reopened.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_writer_evidence_checks_the_actor_and_current_digest() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let session = start(file_tool_options(
        &work,
        &data,
        vec![
            vec![write_owned("seed", "my version")],
            vec![],
            vec![write_owned("other-agent-write", "different actor")],
            vec![],
            vec![write_owned("stale-write", "unexpected overwrite")],
            vec![],
        ],
    ))
    .await;
    completed_turns(&session, 1).await;
    session
        .create_agent("create-reviewer", "reviewer", AgentConfig::default())
        .unwrap();
    session
        .send(Input::new(
            "review",
            "reviewer",
            "try to overwrite the file",
        ))
        .unwrap();
    completed_turns(&session, 2).await;
    assert_eq!(
        "full_snapshot_required",
        result_for(&session, "other-agent-write").1["reason_code"]
    );

    std::fs::write(work.path().join("owned.txt"), "external").unwrap();
    session
        .send(Input::new("update", "main", "try to overwrite the file"))
        .unwrap();
    completed_turns(&session, 3).await;
    assert_eq!(
        "snapshot_stale",
        result_for(&session, "stale-write").1["reason_code"]
    );
    assert_eq!(
        "external",
        std::fs::read_to_string(work.path().join("owned.txt")).unwrap()
    );
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shortening_a_numbered_page_cannot_make_a_duplicate_edit_unique() {
    let source = format!("same\nsame\n{}", "x".repeat(990));
    for budget in [2048, 1024] {
        let work = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let path = work.path().join("owned.txt");
        std::fs::write(&path, &source).unwrap();
        let (requests, mut received) = mpsc::unbounded_channel();
        let mut options = SessionOptions::new(work.path(), data.path(), common::test_config());
        options.limits.max_batch_evidence_bytes = budget;
        options.model_adapter = Some(Arc::new(FileToolModel {
            requests: Some(requests),
            ..FileToolModel::new([
                vec![(
                    "first",
                    "read_file",
                    json!({"path":"owned.txt","start_line":1,"limit":1}),
                )],
                vec![(
                    "second",
                    "read_file",
                    json!({"path":"owned.txt","start_line":2,"limit":2}),
                )],
                vec![edit_owned("edit", "same", "changed")],
                vec![],
            ])
        }));
        let session = start(options).await;
        completed_turns(&session, 1).await;
        let _initial = received.try_recv().unwrap();
        let _after_first = received.try_recv().unwrap();
        let request = received.try_recv().unwrap();
        assert!(admitted_output(&request, "first").starts_with("1\tsame\n"));
        let second = admitted_output(&request, "second");
        assert!(second.starts_with("2\tsame\n"));
        assert_eq!(budget == 1024, second.contains("Batch preview truncated"));
        assert_eq!("error", result_for(&session, "edit").0);
        assert_eq!(source, std::fs::read_to_string(path).unwrap());
        session.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn same_batch_read_can_locate_an_edit_but_cannot_authorize_whole_file_changes() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let original = "x".repeat(2048);
    let path = work.path().join("owned.txt");
    let duplicates = work.path().join("duplicates.txt");
    std::fs::write(&path, &original).unwrap();
    std::fs::write(&duplicates, "same\nsame\n").unwrap();
    let (requests, mut received) = mpsc::unbounded_channel();
    let mut options = SessionOptions::new(work.path(), data.path(), common::test_config());
    options.limits.max_batch_evidence_bytes = 1024;
    options.model_adapter = Some(Arc::new(FileToolModel {
        requests: Some(requests),
        ..FileToolModel::new([
            vec![
                ("whole", "read_file", json!({"path":"owned.txt"})),
                write_owned("overwrite", "unexpected"),
                (
                    "replace",
                    "edit_file",
                    json!({"path":"owned.txt","old_text":"x","new_text":"y","replace_all":true}),
                ),
                ("delete", "remove_file", json!({"path":"owned.txt"})),
                (
                    "range",
                    "read_file",
                    json!({"path":"duplicates.txt","start_line":2,"limit":1}),
                ),
                (
                    "local",
                    "edit_file",
                    json!({"path":"duplicates.txt","old_text":"same","new_text":"second"}),
                ),
            ],
            vec![write_owned("after-clipping", "still unexpected")],
            vec![],
        ])
    }));
    let session = start(options).await;
    completed_turns(&session, 1).await;
    let (_, read) = result_for(&session, "whole");
    assert_eq!(true, read["is_full_file_snapshot"]);
    assert_eq!(original, read["raw_text"]);
    let _first = received.try_recv().unwrap();
    let next = received.try_recv().unwrap();
    let shown = admitted_output(&next, "whole");
    assert!(shown.len() < original.len());
    for id in ["overwrite", "replace", "delete", "after-clipping"] {
        let (status, facts) = result_for(&session, id);
        assert_eq!("error", status, "{id}: {facts}");
        assert_eq!("full_snapshot_required", facts["reason_code"], "{id}");
    }
    assert_eq!(original, std::fs::read_to_string(path).unwrap());
    assert_eq!("ok", result_for(&session, "local").0);
    assert_eq!(
        "same\nsecond\n",
        std::fs::read_to_string(duplicates).unwrap()
    );
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_mutations_wait_for_visible_reads_and_confirmed_full_writes() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let path = work.path().join("owned.txt");
    std::fs::write(&path, "before").unwrap();
    let remove = |id| (id, "remove_file", json!({"path":"owned.txt"}));
    let session = start(file_tool_options(
        &work,
        &data,
        vec![
            vec![
                ("read", "read_file", json!({"path":"owned.txt"})),
                write_owned("before-display", "unexpected"),
            ],
            vec![
                write_owned("after-display", "after"),
                remove("before-confirmation"),
            ],
            vec![remove("after-confirmation")],
            vec![],
        ],
    ))
    .await;
    completed_turns(&session, 1).await;
    assert_eq!(
        "full_snapshot_required",
        result_for(&session, "before-display").1["reason_code"]
    );
    assert_eq!("ok", result_for(&session, "after-display").0);
    assert_eq!(
        "snapshot_stale",
        result_for(&session, "before-confirmation").1["reason_code"]
    );
    assert_eq!("ok", result_for(&session, "after-confirmation").0);
    assert!(!path.exists());
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_replace_all_can_reuse_a_write_after_the_model_receives_confirmation() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut before = edit_owned("before-confirmation", "first", "premature");
    before.2["replace_all"] = json!(true);
    let mut after = edit_owned("after-confirmation", "first", "confirmed");
    after.2["replace_all"] = json!(true);
    let session = start(file_tool_options(
        &work,
        &data,
        vec![
            vec![write_owned("seed", "first\nfirst\n"), before],
            vec![after],
            vec![],
        ],
    ))
    .await;
    completed_turns(&session, 1).await;
    assert_eq!("ok", result_for(&session, "seed").0);
    assert_eq!(
        "full_snapshot_required",
        result_for(&session, "before-confirmation").1["reason_code"]
    );
    assert_eq!("ok", result_for(&session, "after-confirmation").0);
    assert_eq!(
        "confirmed\nconfirmed\n",
        std::fs::read_to_string(work.path().join("owned.txt")).unwrap()
    );
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_disjoint_edits_preserve_unrelated_changes_without_rereading() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let path = work.path().join("owned.txt");
    std::fs::write(&path, "header\nalpha\nbeta\ngamma\ndelta\n").unwrap();

    let model = Arc::new(FileToolModel::new([
        vec![
            edit_owned("batch-first", "alpha", "one"),
            edit_owned("batch-second", "beta", "two"),
        ],
        vec![edit_owned("later-first", "gamma", "three")],
        vec![edit_owned("later-second", "delta", "four")],
        vec![],
    ]));
    let mut options = SessionOptions::new(work.path(), data.path(), common::test_config());
    options.model_adapter = Some(model.clone());
    let session = start(options).await;
    completed_turns(&session, 1).await;
    for id in ["batch-first", "batch-second", "later-first", "later-second"] {
        let (status, facts) = result_for(&session, id);
        assert_eq!("ok", status, "{id}: {facts}");
        assert_eq!(1, facts["replacement_count"]);
    }
    assert_eq!(
        "header\none\ntwo\nthree\nfour\n",
        std::fs::read_to_string(&path).unwrap()
    );

    let mut pinned = edit_owned("pinned", "two", "rejected");
    pinned.2["expected_version"] = result_for(&session, "later-second").1["content_hash"].clone();
    std::fs::write(&path, "updated header\none\ntwo\nthree\nfour\n").unwrap();
    model.steps.lock().unwrap().extend([
        vec![pinned],
        vec![edit_owned("unpinned", "two", "second")],
        vec![],
    ]);
    session
        .send(Input::new("follow-up", "main", "update the second value"))
        .unwrap();
    completed_turns(&session, 2).await;
    let (status, facts) = result_for(&session, "pinned");
    assert_eq!("error", status);
    assert_eq!("snapshot_stale", facts["reason_code"]);
    assert_eq!("ok", result_for(&session, "unpinned").0);
    assert_eq!(
        "updated header\none\nsecond\nthree\nfour\n",
        std::fs::read_to_string(&path).unwrap()
    );
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn script_single_edits_work_across_actions_and_executions() {
    let work = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let session = start(file_tool_options(
        &work,
        &data,
        vec![
            vec![(
                "script",
                "run_js",
                json!({"code":r#"
const first = await tools.write_file({path:"owned.txt",content:"alpha"});
const second = await tools.write_file({path:"owned.txt",content:"beta"});
const edit = await tools.edit_file({path:"owned.txt",old_text:"beta",new_text:"gamma"});
const followUp = await tools.edit_file({path:"owned.txt",old_text:"gamma",new_text:"delta"});
const independent = await tools.write_file({path:"vm.txt",content:"observed"});
return [first.bytes_written,second.bytes_written,edit.replacement_count,
    followUp.replacement_count,independent.bytes_written];
"#}),
            )],
            vec![(
                "new-vm",
                "run_js",
                json!({"code":r#"
const reason = await tools.write_file({path:"vm.txt",content:"rejected"})
    .catch(error => error.reason_code);
const edit = await tools.edit_file({path:"vm.txt",old_text:"observed",new_text:"different VM"});
return [reason,edit.replacement_count];
"#}),
            )],
            vec![],
        ],
    ))
    .await;
    completed_turns(&session, 1).await;
    assert_eq!(
        json!([5, 4, 1, 1, 8]),
        script_facts(&session).unwrap().value
    );
    let facts = WorkspaceScriptFacts::from_structured(&result_for(&session, "new-vm").1).unwrap();
    assert_eq!(json!(["snapshot_required", 1]), facts.value);
    assert_eq!(
        "delta",
        std::fs::read_to_string(work.path().join("owned.txt")).unwrap()
    );
    assert_eq!(
        "different VM",
        std::fs::read_to_string(work.path().join("vm.txt")).unwrap()
    );
    session.close().await.unwrap();
}
