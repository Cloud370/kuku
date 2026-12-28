use std::sync::Arc;

use httpmock::prelude::MockServer;
use serde_json::json;

use kuku::event::EventPayload;
use kuku::permission::{AuthorizationDecision, ToolAuthorization, ToolAuthorizer};
use kuku::{AgentConfig, AgentStatus, Input, Session};

use super::{fixture, options, settled, tool, tool_count};

#[derive(Debug)]
struct Deferred;

impl ToolAuthorizer for Deferred {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        assert_eq!("main", action.agent);
        assert_eq!("run_command", action.tool.name);
        let expected = crate::common::shell_args("echo authorized");
        assert_eq!(expected["program"], action.args["program"]);
        assert_eq!(expected["args"], action.args["args"]);
        assert_eq!(
            Some(std::ffi::OsStr::new("authorized-dir")),
            action.workspace.file_name()
        );
        assert_eq!(json!(action.workspace), action.args["cwd"]);
        Ok(AuthorizationDecision::Defer)
    }
}

#[tokio::test]
async fn exact_authorization_survives_close_and_rejects_stale_replies() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::create_dir(workspace.path().join("authorized-dir")).unwrap();
    let mut args = crate::common::shell_args("echo authorized");
    args["cwd"] = json!("authorized-dir");
    let first = fixture(
        &server,
        |request| tool_count(request) == 0,
        json!({"tool_calls":[tool("command", "run_command", args)]}),
        "tool_calls",
    )
    .await;
    let last = fixture(
        &server,
        |request| tool_count(request) == 1,
        json!({"content":"authorized"}),
        "stop",
    )
    .await;
    let mut original = options(&server, workspace.path(), data.path());
    original.authorizer = Arc::new(Deferred);
    let session = Session::open(original.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    session
        .send(Input::new("input", "main", "run exact command"))
        .unwrap();
    let waiting = settled(&session, "main").await;
    assert_eq!(
        AgentStatus::Waiting,
        waiting.status,
        "{:?}",
        waiting.last_error
    );
    let request = waiting.permission.unwrap();
    assert!(
        session
            .reply_permission("wrong", "main", "unrelated", true)
            .is_err()
    );
    let mut reopen = original;
    reopen.session_id = Some(session.id().into());
    session.close().await.unwrap();
    let session = Session::open(reopen).await.unwrap();
    let receipt = session
        .reply_permission("reply", "main", &request.id, true)
        .unwrap();
    assert_eq!(
        Some(receipt.clone()),
        session
            .reply_permission_receipt("reply", "main", &request.id, true)
            .unwrap()
    );
    assert!(
        session
            .reply_permission_receipt("reply", "main", &request.id, false)
            .is_err()
    );
    assert_eq!(
        receipt,
        session
            .reply_permission("reply", "main", &request.id, true)
            .unwrap()
    );
    let done = settled(&session, "main").await;
    assert_eq!(AgentStatus::Idle, done.status, "{:?}", done.last_error);
    assert!(session.events(0, 256).unwrap().iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolResult { tool_call_id, status, structured: Some(facts), .. }
            if tool_call_id == "command" && status == "ok" && facts["exit_code"] == 0
            && facts["output_preview"].as_str().is_some_and(|s| s.trim() == "authorized")
    )));
    assert!(
        session
            .reply_permission("stale", "main", &request.id, true)
            .is_err()
    );
    session.close().await.unwrap();
    first.assert_hits_async(1).await;
    last.assert_hits_async(1).await;
}

#[cfg(unix)]
#[tokio::test]
async fn delegation_approval_binds_the_resolved_workspace_across_reopen() {
    use std::fs;
    use std::os::unix::fs::symlink;

    #[derive(Debug)]
    struct DeferDelegation(std::path::PathBuf);

    impl ToolAuthorizer for DeferDelegation {
        fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
            assert_eq!(action.tool.name, "delegate");
            assert_eq!(action.args["workspace"], json!(self.0));
            Ok(AuthorizationDecision::Defer)
        }
    }

    for replace_target in [false, true] {
        let server = MockServer::start_async().await;
        let root = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let sender = root.path().join("sender");
        let approved = sender.join("approved");
        let alias = sender.join("alias");
        let other = root.path().join("other");
        fs::create_dir_all(&approved).unwrap();
        fs::create_dir(&other).unwrap();
        symlink(&approved, &alias).unwrap();
        let approved = approved.canonicalize().unwrap();
        let first = fixture(
            &server,
            |_| true,
            json!({"tool_calls":[tool("assign", "delegate", json!({
                "name":"worker", "workspace":"alias", "task":"Review", "tools":[]
            }))]}),
            "tool_calls",
        )
        .await;
        let mut reopen = options(&server, root.path(), data.path());
        reopen.authorizer = Arc::new(DeferDelegation(approved.clone()));
        let session = Session::open(reopen.clone()).await.unwrap();
        session
            .create_agent(
                "create",
                "main",
                AgentConfig {
                    workspace: Some(sender),
                    ..Default::default()
                },
            )
            .unwrap();
        session
            .send(Input::new("input", "main", "Delegate review"))
            .unwrap();
        let request = settled(&session, "main").await.permission.unwrap();
        assert_eq!(request.arguments.unwrap()["workspace"], json!(approved));
        reopen.session_id = Some(session.id().into());
        session.close().await.unwrap();
        first.delete_async().await;

        if replace_target {
            fs::remove_dir(&approved).unwrap();
            symlink(&other, &approved).unwrap();
        } else {
            fs::remove_file(&alias).unwrap();
            symlink(&other, &alias).unwrap();
        }
        let _finish = fixture(&server, |_| true, json!({"content":"done"}), "stop").await;
        let session = Session::open(reopen).await.unwrap();
        session
            .reply_permission("approve", "main", &request.id, true)
            .unwrap();
        let main = settled(&session, "main").await;
        if replace_target {
            assert_eq!(main.status, AgentStatus::Idle, "{:?}", main.last_error);
            assert!(session.agent("worker").is_err());
            let events = session.events(0, 128).unwrap();
            assert!(!events.iter().any(|event| matches!(
                &event.payload,
                EventPayload::Unknown(value) if value["kind"] == "runtime.tool_dispatched"
                    && value["tool_call_id"] == "assign"
            )));
            assert!(events.iter().any(|event| matches!(
                &event.payload,
                EventPayload::ToolResult { tool_call_id, status, model_content, .. }
                    if tool_call_id == "assign" && status == "blocked"
                        && model_content.contains("No Agent was created")
                        && model_content.contains("workspace")
            )));
        } else {
            let child = settled(&session, "worker").await;
            assert_eq!(child.config.workspace, Some(approved));
            assert_eq!(child.status, AgentStatus::Idle, "{:?}", child.last_error);
        }
        session.close().await.unwrap();
    }
}

#[derive(Debug)]
struct DeferCommands;

impl ToolAuthorizer for DeferCommands {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        Ok(if action.tool.name == "run_command" {
            AuthorizationDecision::Defer
        } else {
            AuthorizationDecision::Allow
        })
    }
}

#[tokio::test]
async fn question_reply_waits_in_inbox_until_prior_authorization_is_settled() {
    let task = "ask a question and run the command";
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let first = fixture(&server, |request| tool_count(request) == 0, json!({"tool_calls":[
        tool("question", "ask_user", json!({"question":"Which color?","options":["First","Second"],"if_unanswered":"wait"})),
        tool("format", "ask_user", json!({"question":"Which format?","options":["csv","txt"],"if_unanswered":"wait"})),
        tool("command", "run_command", crate::common::shell_args("echo authorized"))
    ]}), "tool_calls").await;
    let last = fixture(
        &server,
        |request| {
            let body = String::from_utf8_lossy(request.body.as_deref().unwrap_or_default());
            tool_count(request) == 3
                && body.matches("blue-answer").count() == 1
                && body.matches("csv-answer").count() == 1
        },
        json!({"content":"answer accepted"}),
        "stop",
    )
    .await;
    let mut original = options(&server, workspace.path(), data.path());
    original.authorizer = Arc::new(DeferCommands);
    let session = Session::open(original.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    session.send(Input::new("input", "main", task)).unwrap();
    let waiting = settled(&session, "main").await;
    assert_eq!(
        AgentStatus::Waiting,
        waiting.status,
        "{:?}",
        waiting.last_error
    );
    assert_eq!(Some(task), waiting.admitted_task.as_deref());
    let question = &waiting.questions[0];
    let format = &waiting.questions[1];
    let permission = waiting.permission.unwrap();
    let receipt = session
        .reply_question("answer", "main", &question.id, "blue-answer")
        .unwrap();
    assert_eq!(
        Some(receipt.clone()),
        session
            .reply_question_receipt("answer", "main", &question.id, "blue-answer")
            .unwrap()
    );
    assert!(
        session
            .reply_question_receipt("answer", "main", &question.id, "different-answer")
            .is_err()
    );
    assert_eq!(
        receipt,
        session
            .reply_question("answer", "main", &question.id, "blue-answer")
            .unwrap()
    );
    let queued_reply = session.agent("main").unwrap();
    assert_eq!(AgentStatus::Waiting, queued_reply.status);
    assert_eq!(1, queued_reply.pending_inputs);
    assert_eq!(None, queued_reply.queued_task);
    session
        .reply_question("second-answer", "main", &format.id, "csv-answer")
        .unwrap();
    let mut reopen = original;
    reopen.session_id = Some(session.id().into());
    session.close().await.unwrap();
    let session = Session::open(reopen).await.unwrap();
    let restored = session.agent("main").unwrap();
    assert_eq!(Some(task), restored.admitted_task.as_deref());
    assert_eq!(None, restored.queued_task);
    assert!(session.pending_wakes().is_empty());
    assert!(session.agent_view("main").unwrap().pending_wakes.is_empty());
    assert!(!session.wake_input(&receipt).unwrap());
    assert_eq!(
        session.agent("main").unwrap().permission.as_ref(),
        Some(&permission)
    );
    let mut observer = session.observe(0);
    session
        .reply_permission("allow", "main", &permission.id, true)
        .unwrap();
    let done = settled(&session, "main").await;
    assert_eq!(AgentStatus::Idle, done.status, "{:?}", done.last_error);
    assert_eq!(Some("answer accepted"), done.last_output.as_deref());
    assert!(!session.wake_input(&receipt).unwrap());
    let mut completions = 0;
    while let Some(observation) = observer.try_next().unwrap() {
        if let kuku::Observation::Live { event, .. } = observation
            && let kuku::UiEvent::Done { output, .. } = *event
        {
            completions += 1;
            assert_eq!(output.model_request_count, 2);
            assert_eq!(
                output.tool_summary,
                kuku::ToolSummary {
                    total_calls: 3,
                    names: vec!["ask_user".into(), "run_command".into()],
                    rounds: 1,
                    ..Default::default()
                }
            );
            let usage = output.usage.unwrap();
            assert_eq!(usage.input_tokens, Some(200));
            assert_eq!(usage.output_tokens, Some(40));
        }
    }
    assert_eq!(completions, 1);
    assert_eq!(done.turn, waiting.turn);
    assert_eq!(Some(task), done.admitted_task.as_deref());
    assert!(session.events(0, 256).unwrap().iter().any(|event| matches!(&event.payload, EventPayload::MessageUser { text, .. } if text == "blue-answer")));
    assert!(
        session
            .reply_question("stale", "main", &question.id, "ignored")
            .is_err()
    );
    session.close().await.unwrap();
    first.assert_hits_async(1).await;
    last.assert_hits_async(1).await;
}

#[tokio::test]
async fn independent_same_protocol_agents_restore_permissions_in_reverse_order() {
    let first_server = MockServer::start_async().await;
    let second_server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let first_request = fixture(&first_server, |request| tool_count(request) == 0, json!({"tool_calls":[tool("command", "run_command", crate::common::shell_args("echo first"))]}), "tool_calls").await;
    let first_final = fixture(
        &first_server,
        |request| tool_count(request) == 1,
        json!({"content":"first done"}),
        "stop",
    )
    .await;
    let second_request = fixture(&second_server, |request| tool_count(request) == 0 && !String::from_utf8_lossy(request.body.as_deref().unwrap_or_default()).contains("MAIN_SECRET"), json!({"tool_calls":[tool("command", "run_command", crate::common::shell_args("echo second"))]}), "tool_calls").await;
    let second_final = fixture(
        &second_server,
        |request| {
            tool_count(request) == 1
                && !String::from_utf8_lossy(request.body.as_deref().unwrap_or_default())
                    .contains("MAIN_SECRET")
        },
        json!({"content":"second done"}),
        "stop",
    )
    .await;
    let mut original = options(&first_server, workspace.path(), data.path());
    let mut connection = original.config.providers["openai"].clone();
    connection.base_url = second_server.url("");
    original
        .config
        .providers
        .insert("second".into(), connection);
    let model = original.config.default_model.model.clone();
    original.config.models.insert(
        kuku::ModelRef::new("second", &model),
        original.config.models[&original.config.default_model].clone(),
    );
    original.authorizer = Arc::new(DeferCommands);
    original.limits.max_model_requests = 1;
    let session = Session::open(original.clone()).await.unwrap();
    session
        .create_agent("first", "main", AgentConfig::default())
        .unwrap();
    session
        .create_agent(
            "second",
            "reviewer",
            AgentConfig {
                connection: Some("second".into()),
                model: Some(model),
                ..Default::default()
            },
        )
        .unwrap();
    session
        .send(Input::new("input-a", "main", "MAIN_SECRET first task"))
        .unwrap();
    session
        .send(Input::new(
            "input-b",
            "reviewer",
            "independent selected material",
        ))
        .unwrap();
    let first = settled(&session, "main").await.permission.unwrap();
    let second = settled(&session, "reviewer").await.permission.unwrap();
    assert_ne!(first.turn, second.turn);
    let mut reopen = original;
    reopen.session_id = Some(session.id().into());
    session.close().await.unwrap();
    let session = Session::open(reopen).await.unwrap();
    session
        .reply_permission("reply-b", "reviewer", &second.id, true)
        .unwrap();
    let second = settled(&session, "reviewer").await;
    assert_eq!(AgentStatus::Idle, second.status, "{:?}", second.last_error);
    assert_eq!(AgentStatus::Waiting, session.agent("main").unwrap().status);
    session
        .reply_permission("reply-a", "main", &first.id, true)
        .unwrap();
    let first = settled(&session, "main").await;
    assert_eq!(AgentStatus::Idle, first.status, "{:?}", first.last_error);
    session.close().await.unwrap();
    first_request.assert_hits_async(1).await;
    first_final.assert_hits_async(1).await;
    second_request.assert_hits_async(1).await;
    second_final.assert_hits_async(1).await;
}

#[tokio::test]
async fn cancelling_a_durable_wait_expires_both_question_and_authorization() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let model = fixture(&server, |_| true, json!({"tool_calls":[
        tool("question", "ask_user", json!({"question":"Continue?","options":["First","Second"],"if_unanswered":"wait"})),
        tool("fallback", "ask_user", json!({"question":"Which zone?","options":["local","UTC"],"if_unanswered":"use_first"})),
        tool("command", "run_command", crate::common::shell_args("echo never-dispatched"))
    ]}), "tool_calls").await;
    let mut reopen = options(&server, workspace.path(), data.path());
    reopen.authorizer = Arc::new(DeferCommands);
    let session = Session::open(reopen.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    session
        .send(Input::new("input", "main", "wait for host input"))
        .unwrap();
    let waiting = settled(&session, "main").await;
    assert_eq!(waiting.questions.len(), 2);
    let question = &waiting.questions[0];
    let fallback = &waiting.questions[1];
    let permission = waiting.permission.unwrap();
    assert!(
        session
            .expire_question("main", &fallback.id, u64::MAX)
            .unwrap()
    );
    let waiting = session.agent("main").unwrap();
    assert_eq!(waiting.status, AgentStatus::Waiting);
    assert_eq!(waiting.permission.as_ref(), Some(&permission));
    assert_eq!(waiting.pending_inputs, 1);
    session.cancel("main").await.unwrap();
    assert_eq!(AgentStatus::Stopped, session.agent("main").unwrap().status);
    assert!(
        session
            .reply_question("late-answer", "main", &question.id, "too late")
            .is_err()
    );
    assert!(
        session
            .reply_permission("late-allow", "main", &permission.id, true)
            .is_err()
    );
    assert!(session.events(0, 256).unwrap().iter().any(|event| matches!(&event.payload, EventPayload::ToolResult { tool_call_id, status, .. } if tool_call_id == "command" && status == "cancelled")));
    reopen.session_id = Some(session.id().into());
    session.close().await.unwrap();
    let reopened = Session::open(reopen).await.unwrap();
    assert!(reopened.agent("main").unwrap().questions.is_empty());
    assert!(reopened.pending_inputs("main").unwrap().is_empty());
    assert!(reopened.agent("main").unwrap().permission.is_none());
    reopened.close().await.unwrap();
    model.assert_hits_async(1).await;
}
