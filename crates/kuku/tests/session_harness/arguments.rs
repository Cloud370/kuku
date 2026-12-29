use super::*;
use kuku::execution::{WorkspaceActionReceipt, WorkspaceActionState};
use kuku::permission::PermissionMode;

#[tokio::test]
async fn invalid_native_arguments_never_reach_authorization_or_dispatch() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("note.txt");
    fs::write(&file, "old").unwrap();
    let (mut options, mut calls) = options(&root);
    let host = Arc::new(Host::default());
    options.authorizer = host.clone();
    options.permission_mode = PermissionMode::Full;
    options.limits.job_foreground_wait_ms = 60_000;
    let session = Session::open(options).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    let receipt = session
        .send(Input::new("input", "main", "Check the arguments."))
        .unwrap();
    let (request, propose) = next(&mut calls, "main").await;

    // A unique edit needs no prior read. A non-string search root must never become ".".
    let mut batch = vec![
        (
            "version",
            "edit_file",
            json!({"path":"note.txt","old_text":"old","new_text":"new","expectedVersion":"stale"}),
        ),
        (
            "replace",
            "edit_file",
            json!({"path":"note.txt","old_text":"old","new_text":"new","replace_all":"true"}),
        ),
        (
            "create",
            "write_file",
            json!({"path":"new.txt","content":"new","expectedVersion":"stale"}),
        ),
        ("root", "find_files", json!({"path":["src"]})),
        ("range", "read_file", json!({"path":"note.txt","limit":0})),
    ];
    let code = format!(
        r#"
        for (const [id, name, args] of {cases}) {{
            const status = await tools[name](args).then(() => "ok", error => error.status);
            if (status !== "error") return id;
        }}
        return true;
        "#,
        cases = json!(batch)
    );
    batch.extend([
        ("filter", "query_session", json!({"conversation":["main"]})),
        (
            "delegate",
            "delegate",
            json!({"task":"Review","tools":null}),
        ),
        (
            "timeout",
            "run_js",
            json!({"code":"return 1","timeout_ms":1}),
        ),
        (
            "duration",
            "run_js",
            json!({"code":"return 1","timeout":2.0}),
        ),
        ("script", "run_js", json!({"code":code})),
    ]);
    let mut pending: std::collections::HashSet<_> = batch.iter().map(|call| call.0).collect();
    propose.send(Reply::Batch(batch)).unwrap();
    let (_, finish) = next(&mut calls, "main").await;
    finish.send(Reply::Text("Done.")).unwrap();
    assert_eq!(
        wait(&session, &receipt).await,
        completed(request.turn, "Done.")
    );

    // Only the valid outer script should have reached the host.
    assert_eq!(*host.checked.lock().unwrap(), ["script"]);
    for event in session.events(0, 128).unwrap() {
        if let Some(action) = WorkspaceActionReceipt::from_event(&event).unwrap() {
            assert_ne!(action.status, WorkspaceActionState::Dispatched);
        }
        match event.payload {
            EventPayload::Unknown(data) if data["kind"] == "runtime.tool_dispatched" => {
                assert_eq!(data["tool_call_id"], "script");
            }
            EventPayload::ToolResult {
                tool_call_id,
                status,
                structured,
                ..
            } => {
                assert!(pending.remove(tool_call_id.as_str()), "{tool_call_id}");
                if tool_call_id == "script" {
                    assert_eq!(status, "ok");
                    assert_eq!(structured.unwrap()["value"], true);
                } else {
                    assert_eq!(status, "error", "{tool_call_id}");
                }
            }
            _ => {}
        }
    }
    assert!(pending.is_empty(), "{pending:?}");
    assert_eq!(session.agents().len(), 1);
    assert_eq!(fs::read_to_string(file).unwrap(), "old");
    assert!(!root.path().join("new.txt").try_exists().unwrap());
    session.close().await.unwrap();
}
