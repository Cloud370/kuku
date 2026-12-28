use super::*;
use kuku::permission::PermissionMode;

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
