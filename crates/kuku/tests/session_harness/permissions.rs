use super::*;
use kuku::permission::PermissionMode;

fn write_options(
    root: &tempfile::TempDir,
) -> (SessionOptions, mpsc::UnboundedReceiver<Call>, Arc<Host>) {
    let (mut options, calls) = options(root);
    let host = Arc::new(Host::default());
    options.permission_mode = PermissionMode::Ask;
    options.authorizer = host.clone();
    options.tools = vec![Arc::new(FileTool(WRITE, ToolAccess::Write, host.clone()))];
    (options, calls, host)
}

async fn lose_approved_worker(
    session: Session,
    calls: &mut mpsc::UnboundedReceiver<Call>,
    after_start: bool,
) {
    let (review, propose) = next(calls, "reviewer").await;
    propose
        .send(Reply::Batch(vec![(
            "write",
            WRITE,
            json!({"path":"fixture"}),
        )]))
        .unwrap();
    let approval = session
        .wait_for_agent("reviewer")
        .await
        .unwrap()
        .permission
        .unwrap();
    let grant = session
        .reply_permission("grant", "reviewer", &approval.id, true)
        .unwrap();
    // Cut either side of ExecutionStarted, before the scheduled worker runs.
    let started = session.agent("reviewer").unwrap().execution_id.unwrap();
    assert!(started > grant.event_id);
    let cut = if after_start { started } else { grant.event_id };
    settlement::cut_before_settlement(session, review.turn, |event| event.id == cut).await;
}

fn rewind(session: &Session, command_id: &str) {
    let (id, text) = session
        .events(0, 128)
        .unwrap()
        .into_iter()
        .find_map(|event| match event.payload {
            EventPayload::MessageUser { delivery, text, .. }
                if delivery.command_id == command_id =>
            {
                Some((event.id, text))
            }
            _ => None,
        })
        .unwrap();
    session
        .rewind_message("rewind", "reviewer", id, &text, false)
        .unwrap();
}

#[tokio::test]
async fn rewinding_an_approved_assignment_retires_its_reply_and_dispatch() {
    for after_start in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (options, mut calls, host) = write_options(&root);
        let options = options.with_harness("main", Arc::new(Coordinator::default()));
        let session = Session::open(options.clone()).await.unwrap();
        create_agents(&session);
        session
            .send(Input::new("prior", "reviewer", "Earlier task."))
            .unwrap();
        next(&mut calls, "reviewer")
            .await
            .1
            .send(Reply::Text("Done."))
            .unwrap();
        session.wait_for_agent("reviewer").await.unwrap();

        session.send(Input::new("review", "main", TASK)).unwrap();
        let delegate = session
            .wait_for_agent("main")
            .await
            .unwrap()
            .permission
            .unwrap();
        session
            .reply_permission("delegate", "main", &delegate.id, true)
            .unwrap();
        lose_approved_worker(session, &mut calls, after_start).await;

        let session = Session::open(options.clone()).await.unwrap();
        let request = session
            .agent("reviewer")
            .unwrap()
            .assignment
            .unwrap()
            .request;
        rewind(&session, "prior");
        let child = session.agent("reviewer").unwrap();
        assert_eq!(child.status, AgentStatus::Idle);
        assert!(child.assignment.is_none() && child.assignment_task.is_none());
        assert_eq!(
            session.input_status("reviewer", &request).unwrap(),
            InputStatus::Withdrawn
        );
        let reports = session.pending_inputs("main").unwrap();
        assert_eq!(reports.len(), 1);
        assert_eq!(
            reports[0].input.source,
            InputSource::Result {
                agent: "reviewer".into(),
                request,
                status: DelegationStatus::Cancelled,
            }
        );
        session.close().await.unwrap();

        let session = Session::open(options).await.unwrap();
        session.advance("reviewer").unwrap();
        assert!(session.active_executions().is_empty());
        let later = session
            .send(Input::new("later", "reviewer", "Separate task."))
            .unwrap();
        let (fresh, finish) = next(&mut calls, "reviewer").await;
        finish.send(Reply::Text("Private reply.")).unwrap();
        assert_eq!(
            wait(&session, &later).await,
            completed(fresh.turn, "Private reply.")
        );
        assert_eq!(session.pending_inputs("main").unwrap(), reports);
        assert!(host.executed.lock().unwrap().is_empty());
        assert!(calls.try_recv().is_err());
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn partial_rewind_retries_surviving_work_without_the_discarded_approval() {
    let root = tempfile::tempdir().unwrap();
    let (options, mut calls, host) = write_options(&root);
    let session = Session::open(options.clone()).await.unwrap();
    create_agents(&session);
    session
        .send(Input {
            activation: Activation::Enqueue,
            ..Input::new("keep", "reviewer", "Keep this request.")
        })
        .unwrap();
    session
        .send(Input::new("remove", "reviewer", "Discard this request."))
        .unwrap();
    lose_approved_worker(session, &mut calls, false).await;

    let session = Session::open(options).await.unwrap();
    rewind(&session, "remove");
    session.advance("reviewer").unwrap();
    let (request, finish) = next(&mut calls, "reviewer").await;
    let body = request.body.to_string();
    assert_eq!(body.matches("Keep this request.").count(), 1);
    assert!(!body.contains("Discard this request."));
    finish.send(Reply::Text("Done.")).unwrap();
    assert_eq!(
        session.wait_for_agent("reviewer").await.unwrap().status,
        AgentStatus::Idle
    );
    assert!(host.executed.lock().unwrap().is_empty());
    session.close().await.unwrap();
}

#[derive(Debug)]
struct WriteGate {
    entered: tokio::sync::Notify,
    resume: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl ToolAuthorizer for WriteGate {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        assert_eq!(action.tool.name, "write_file");
        assert_eq!(action.tool_call_id, "write");
        assert_eq!(action.args["path"], "output.txt");
        let resume = self.resume.lock().unwrap().take();
        if let Some(resume) = resume {
            self.entered.notify_one();
            resume.recv_timeout(WAIT).unwrap();
        }
        Ok(AuthorizationDecision::Allow)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn switching_to_read_only_while_the_host_decides_prevents_dispatch() {
    let root = tempfile::tempdir().unwrap();
    let (mut options, mut calls) = options(&root);
    let (release, resume) = std::sync::mpsc::channel();
    let gate = Arc::new(WriteGate {
        entered: tokio::sync::Notify::new(),
        resume: Mutex::new(Some(resume)),
    });
    options.permission_mode = PermissionMode::Full;
    options.authorizer = gate.clone();
    let session = Session::open(options).await.unwrap();
    session
        .create_agent(
            "create",
            "main",
            AgentConfig {
                tools: Some(vec!["write_file".into()]),
                ..Default::default()
            },
        )
        .unwrap();
    let receipt = session
        .send(Input::new("input", "main", "Create a file."))
        .unwrap();
    let (request, propose) = next(&mut calls, "main").await;
    propose
        .send(Reply::Batch(vec![(
            "write",
            "write_file",
            json!({"path":"output.txt", "content":"forbidden"}),
        )]))
        .unwrap();

    // The synchronous host callback runs on another worker. Change the Session
    // mode after authorization starts and before the host returns Allow.
    timeout(WAIT, gate.entered.notified()).await.unwrap();
    assert_eq!(session.permission_mode(), PermissionMode::Full);
    session.set_permission_mode(PermissionMode::ReadOnly);
    release.send(()).unwrap();

    let (followup, finish) = next(&mut calls, "main").await;
    assert_eq!(followup.turn, request.turn);
    let paired: Vec<_> = followup.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .collect();
    assert_eq!(paired.len(), 1);
    assert_eq!(paired[0]["tool_call_id"], "write");
    let feedback = paired[0]["content"].as_str().unwrap();
    assert!(!feedback.is_empty());
    finish.send(Reply::Text("No file created.")).unwrap();
    assert_eq!(
        wait(&session, &receipt).await,
        completed(request.turn, "No file created.")
    );

    let events = session.events(0, 128).unwrap();
    assert!(
        !events
            .iter()
            .any(|event| event.payload.kind_name() == "runtime.tool_dispatched")
    );
    let results: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ToolResult {
                turn,
                tool_call_id,
                status,
                model_content,
                ..
            } => Some((
                *turn,
                tool_call_id.as_str(),
                status.as_str(),
                model_content.as_str(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(results, [(request.turn, "write", "blocked", feedback)]);
    session.close().await.unwrap();
    assert!(!root.path().join("output.txt").try_exists().unwrap());
}
