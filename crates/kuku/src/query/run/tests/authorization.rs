use super::*;
use crate::permission::PermissionMode;

#[tokio::test]
async fn preparation_write_failure_stops_before_authorization() {
    let mut fixture = Fixture::new().await;
    fixture.session().set_permission_mode(PermissionMode::Ask);
    fixture.queue_command().await;
    let writer = crate::event::EventStore::open(fixture.session().events_path()).unwrap();
    let before = writer.last_id();
    writer.fail_next_write_for_test();
    let failed = fixture.drive().await;
    assert!(
        matches!(failed, Err(DriveFailure::Execution(Error::Io(error)))
        if error.to_string().contains("cannot commit event"))
    );
    assert_eq!(writer.last_id(), before);
    assert!(fixture.run.batch.slots.is_empty());
}

#[tokio::test]
async fn stale_execution_or_turn_cannot_decide_dispatch_or_record_cleanup() {
    let mut fixture = Fixture::new().await;
    fixture.session().set_permission_mode(PermissionMode::Ask);
    fixture.queue_command().await;
    let WorkerExit::Permission(request) = fixture.drive().await.unwrap() else {
        panic!("expected a pending permission");
    };
    let before = fixture.events();
    let execution = fixture.run.work.execution;
    let turn = fixture.run.work.turn;
    for (execution, turn) in [(execution + 1, turn), (execution, turn + 1)] {
        let waiting = fixture.run.batch.queue[0].approval.as_mut().unwrap();
        fixture.run.work.execution = execution;
        fixture.run.work.turn = turn;
        waiting.turn = turn;
        assert!(matches!(
            fixture.run.reply_permission(&request.id, false.into()).await,
            Err(Error::ExecutionNotActive(id)) if id == execution
        ));
        assert!(matches!(
            fixture.session().mark_tool_dispatch("main", execution, turn, &request.tool_call_id, &request.tool, crate::permission::DispatchAccess::Write),
            Err(Error::ExecutionNotActive(id)) if id == execution
        ));
        fixture.add_slot("late", WorkspaceAccess::Independent);
        let mut result = ToolResultEnvelope::cancelled("late result");
        result.faults.cleanup_incomplete = true;
        assert!(matches!(
            fixture.run.slot_event("late".into(), SlotEvent::Done(result)),
            Err(Error::ExecutionNotActive(id)) if id == execution
        ));
        assert!(matches!(
            fixture.run.cleanup(StopSource::Host).await,
            Err(Error::ExecutionNotActive(id)) if id == execution
        ));
        assert_eq!(fixture.run.batch.queue.len(), 1);
        assert_eq!(fixture.events(), before);
    }
}

#[tokio::test]
async fn stop_blocks_dispatch_but_keeps_the_owned_result_and_its_committed_read_id() {
    let mut fixture = Fixture::new().await;
    fixture.add_slot("read", WorkspaceAccess::Read);
    let pending = &fixture.run.work;
    pending.session.cancel("main").await.unwrap();
    assert!(matches!(
        pending.session.mark_tool_dispatch(
            "main",
            pending.execution,
            pending.turn,
            "new",
            "read_file",
            crate::permission::DispatchAccess::Read
        ),
        Err(Error::ExecutionNotActive(_))
    ));
    let mut observer = pending.session.observe(0);
    fixture.finish_slot(
        "read",
        ToolResultEnvelope::ok(
            "already read",
            "contents",
            serde_json::json!({"kind":"file_content", "read_event_id":0}),
        ),
    );
    fixture.run.cleanup(StopSource::Host).await.unwrap();
    let events = fixture.events();
    let event = events.last().unwrap();
    let EventPayload::ToolResult {
        structured: Some(data),
        status,
        tool_call_id,
        ..
    } = &event.payload
    else {
        panic!("expected an owned tool result");
    };
    assert_eq!(tool_call_id, "read");
    assert_eq!(status, "ok");
    assert_eq!(data["read_event_id"], event.id);
    assert_eq!(data["stop_source"], "host");
    while let Some(observation) = observer.try_next().unwrap() {
        if let crate::Observation::Live { event, .. } = observation
            && let UiEvent::ToolEnd { result, .. } = *event
        {
            assert_eq!(result.as_ref(), Some(data));
            return;
        }
    }
    panic!("missing tool completion");
}

#[tokio::test]
async fn failed_job_control_write_keeps_the_completion_in_the_inbox() {
    let mut fixture = Fixture::new().await;
    let request = crate::session::runtime::JobRequest {
        agent: "main".into(),
        execution_id: fixture.run.work.execution,
        turn: fixture.run.work.turn,
        tool_call_id: "command".into(),
        tool: "run_command".into(),
        command: None,
        output_id: Default::default(),
        output_activity: Default::default(),
        summary: "fixture".into(),
        started: tokio::time::Instant::now(),
        lifetime_ms: 30_000,
        stop: Default::default(),
        blocks_next_step: false,
    };
    let (id, _) = fixture
        .session()
        .detach_job(request, Default::default(), &[], |_| async {
            ToolResultEnvelope::ok("finished", "finished", serde_json::json!({}))
        })
        .unwrap();
    fixture.session().wait_job("main", &id).await.unwrap();
    assert_eq!(fixture.session().agent("main").unwrap().pending_inputs, 1);
    fixture
        .queue("wait", "wait_job", serde_json::json!({"job_id":id}))
        .await;
    fixture.advance().await;
    assert!(fixture.run.batch.slots.contains_key("wait"));

    let writer = crate::event::EventStore::open(fixture.session().events_path()).unwrap();
    let before = writer.last_id();
    writer.fail_next_write_for_test();
    assert!(matches!(
        fixture.run.advance(&mut fixture.cancel).await,
        Err(DriveFailure::Cleanup(Error::Io(_)))
    ));
    assert_eq!(writer.last_id(), before);
    assert_eq!(fixture.session().agent("main").unwrap().pending_inputs, 1);
}

fn tool_end(observer: &mut crate::SessionObserver) -> Option<UiEvent> {
    while let Some(item) = observer.try_next().unwrap() {
        if let crate::Observation::Live { event, .. } = item
            && matches!(&*event, UiEvent::ToolEnd { .. })
        {
            return Some(*event);
        }
    }
    None
}

#[tokio::test]
async fn queued_deny_persists_blocked_tool_result() {
    let mut fixture = Fixture::new().await;
    fixture
        .session()
        .set_permission_mode(PermissionMode::ReadOnly);
    fixture.queue_command().await;
    let mut observer = fixture.session().observe_agent_with_activity(0, "main");
    fixture.advance().await;
    assert!(matches!(fixture.run.phase, WorkerPhase::Ready));
    assert!(matches!(
        tool_end(&mut observer).as_ref(),
        Some(UiEvent::ToolEnd { id, status, result: Some(result), .. })
            if id == "tool_queued" && status == "blocked" && result == &ToolResultEnvelope::blocked_marker()
    ));
    assert!(fixture.events().iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolResult { tool_call_id, status, summary, structured: Some(result), .. }
            if tool_call_id == "tool_queued" && status == "blocked"
                && summary == "the workspace is read-only. You can inspect files, but writes and commands are blocked" && result == &ToolResultEnvelope::blocked_marker()
    )));
}

#[tokio::test]
async fn permission_reply_is_bound_to_the_request_and_current_policy() {
    for allow in [false, true] {
        let mut fixture = Fixture::new().await;
        fixture.session().set_permission_mode(PermissionMode::Ask);
        fixture.queue_command().await;
        let WorkerExit::Permission(request) = fixture.drive().await.unwrap() else {
            panic!("expected a pending permission");
        };
        assert!(matches!(
            fixture
                .run
                .reply_permission("another request", allow.into())
                .await,
            Err(Error::PermissionRequestNotPending(_))
        ));
        fixture
            .session()
            .set_permission_mode(PermissionMode::ReadOnly);
        let mut observer = fixture.session().observe_agent_with_activity(0, "main");
        fixture
            .run
            .reply_permission(&request.id, allow.into())
            .await
            .unwrap();
        let expected = match allow {
            false => ("host", "approval was denied"),
            true => (
                "active_policy",
                "the workspace is read-only. You can inspect files, but writes and commands are blocked",
            ),
        };
        assert!(fixture.run.batch.slots.is_empty());
        assert!(matches!(fixture.run.phase, WorkerPhase::Ready));
        assert!(matches!(
            tool_end(&mut observer).as_ref(),
            Some(UiEvent::ToolEnd { id, status, .. }) if id == "tool_queued" && status == "blocked"
        ));
        assert!(fixture.events().iter().any(|event| matches!(
            &event.payload,
            EventPayload::PermissionDeny { tool_call_id, tool, source, reason, .. }
                if tool_call_id == "tool_queued" && tool == "run_command"
                    && (source.as_str(), reason.as_str()) == expected
        )));
    }
}

#[tokio::test]
async fn inline_skill_tools_do_not_bypass_resolved_registry_membership() {
    use crate::skill::definition::{SkillDefinition, SkillSource};
    use crate::skill::registry::SkillRegistry;

    let mut skill = SkillDefinition {
        name: "review".into(),
        description: "Review code".into(),
        instructions: "Review the changes.".into(),
        source: SkillSource::Project,
        hash: String::new(),
        source_path: None,
        license: None,
        compatibility: None,
        metadata: serde_json::Value::Null,
    };
    skill.hash = skill.compute_hash();
    for tool_name in ["use_skill", "list_skills", "search_skills"] {
        let mut fixture = Fixture::new().await;
        let pending = &mut fixture.run.work;
        pending.selection.no_skills = false;
        pending.skill_registry = Some(
            SkillRegistry::builder()
                .with_definition(skill.clone())
                .build(),
        );
        fixture
            .queue(
                "tool_skill",
                tool_name,
                serde_json::json!({"skill_name": "review", "query": "review"}),
            )
            .await;
        let mut observer = fixture.session().observe_agent_with_activity(0, "main");
        fixture.advance().await;
        assert!(matches!(fixture.run.phase, WorkerPhase::Ready));
        assert!(matches!(
            tool_end(&mut observer).as_ref(),
            Some(UiEvent::ToolEnd { status, summary, .. }) if status == "error" && summary == "unknown tool"
        ));
        assert!(fixture.events().iter().any(|event| matches!(
            &event.payload, EventPayload::ToolResult { status, summary, .. } if status == "error" && summary == "unknown tool"
        )));
    }
}

#[tokio::test]
async fn deferred_decision_waits_for_peers_without_repeating_authorization() {
    use crate::permission::{AuthorizationDecision, ToolAuthorization, ToolAuthorizer};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Debug, Default)]
    struct Review(AtomicUsize);
    impl ToolAuthorizer for Review {
        fn authorize(&self, _: &ToolAuthorization) -> Result<AuthorizationDecision> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(AuthorizationDecision::Defer)
        }
    }

    let review = Arc::new(Review::default());
    let mut fixture = Fixture::with_options(|options| options.authorizer = review.clone()).await;
    fixture.queue_command().await;
    fixture.add_slot("peer", WorkspaceAccess::Independent);
    fixture.advance().await;
    assert_eq!(review.0.load(Ordering::SeqCst), 1);
    assert!(fixture.run.batch.queue[0].approval.is_some());
    assert!(fixture.run.batch.slots.contains_key("peer"));
    fixture.finish_slot(
        "peer",
        ToolResultEnvelope::ok("read", "read", serde_json::json!({})),
    );
    let WorkerExit::Permission(request) = fixture.drive().await.unwrap() else {
        panic!("the deferred action must wait for review");
    };
    assert!(fixture.run.batch.slots.is_empty());
    assert_eq!(
        request.id,
        format!("permission:main:{}:tool_queued", request.turn)
    );
    assert_eq!(review.0.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.events().iter().filter(|event| matches!(
        &event.payload, EventPayload::PermissionRequested { tool_call_id, .. } if tool_call_id == "tool_queued"
    )).count(), 1);
}

#[tokio::test]
async fn failed_authorization_pairs_a_bounded_error_even_after_a_grant() {
    use crate::permission::{AuthorizationDecision, ToolAuthorization, ToolAuthorizer};
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Debug)]
    struct BrokenPolicy(AtomicBool);
    impl ToolAuthorizer for BrokenPolicy {
        fn authorize(&self, _: &ToolAuthorization) -> Result<AuthorizationDecision> {
            if self.0.swap(false, Ordering::SeqCst) {
                return Ok(AuthorizationDecision::Defer);
            }
            Err(Error::InvalidArgument("审批\u{1}".repeat(160_000)))
        }
    }

    for deferred in [true, false] {
        let mut fixture = Fixture::with_options(|options| {
            options.authorizer = Arc::new(BrokenPolicy(AtomicBool::new(deferred)));
            options.limits.max_preview_bytes = 1024;
        })
        .await;
        fixture.queue_command().await;
        if deferred {
            let WorkerExit::Permission(request) = fixture.drive().await.unwrap() else {
                panic!("expected a pending permission");
            };
            fixture
                .run
                .reply_permission(&request.id, true.into())
                .await
                .unwrap();
        } else {
            fixture.advance().await;
        }
        assert!(fixture.run.batch.queue.is_empty() && fixture.run.batch.slots.is_empty());
        let events = fixture.events();
        let count = |kind: &str| {
            events
                .iter()
                .filter(|event| event.payload.kind_name() == kind)
                .count()
        };
        assert_eq!(count("runtime.tool_prepared"), 1);
        assert_eq!(count("runtime.tool_dispatched"), 0);
        assert_eq!(count("tool.result"), 1);
        assert!(events.iter().any(|event| matches!(&event.payload,
            EventPayload::ToolResult { tool_call_id, status, model_content, truncated: true, .. }
            if tool_call_id == "tool_queued" && status == "error" && model_content.len() <= 1024
                && model_content.contains("审批")
        )));
    }
}
