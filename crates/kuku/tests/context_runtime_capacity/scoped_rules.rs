use std::fs;

use super::super::{assert_wire_prefix, tool_count};
use super::*;

fn summary_request(request: &HttpMockRequest) -> bool {
    last_user(&request_body(request)).is_some_and(|text| text.starts_with("Write a checkpoint"))
}

async fn propose_reads<'a>(
    server: &'a MockServer,
    path: &str,
    id: &str,
    stage: fn(&HttpMockRequest) -> bool,
    files: impl Iterator<Item = String>,
) -> httpmock::Mock<'a> {
    let calls: Vec<_> = files
        .enumerate()
        .map(|(index, file)| {
            json!({"id":format!("{id}-{index}"),"type":"function","function":{
                "name":"read_file","arguments":json!({"path":file}).to_string()
            }})
        })
        .collect();
    server
        .mock_async(|when, then| {
            when.method(POST)
                .path(path)
                .matches(stage)
                .matches(|request| {
                    !summary_request(request) && common::capture_http_request(request)
                });
            then.status(200)
                .body(response(json!({"tool_calls":calls}), "tool_calls"));
        })
        .await
}

#[tokio::test]
async fn a_delivered_removal_still_supersedes_old_text_quoted_in_a_checkpoint() {
    let server = MockServer::start_async().await;
    let root = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut config, path) = options(&server, root.path(), data.path());
    config.config.handoff.enabled = true;
    config
        .config
        .models
        .get_mut(&config.config.default_model)
        .unwrap()
        .context_window = Some(65_536);
    let policy = root.path().join("AGENTS.md");
    fs::write(&policy, "OLD_INSTRUCTION").unwrap();
    let model = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            // Deliberately echo stale text in both the old replies and the summary.
            then.status(200)
                .body(response(json!({"content":"OLD_INSTRUCTION"}), "stop"));
        })
        .await;
    let session = Session::open(config).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    send_and_settle(&session, "start", &"evidence ".repeat(700)).await;
    fs::remove_file(policy).unwrap();
    send_and_settle(&session, "follow", "Continue.").await;
    session.compact_command("compact", "main").unwrap();
    idle(&session, "main").await;
    send_and_settle(&session, "after", "Continue after compaction.").await;
    session.close().await.unwrap();
    model.assert_hits_async(4).await;
    let bodies = common::take_http_requests(&path);
    let [first, second, summary, after] = bodies.as_slice() else {
        panic!("expected four requests")
    };
    assert_wire_prefix(first, second);
    assert_wire_prefix(second, summary);
    assert!(summary.to_string().contains("Write a checkpoint"));
    let messages = after["messages"].as_array().unwrap();
    let checkpoint = messages
        .iter()
        .position(|m| m.to_string().contains("<kuku_checkpoint>"))
        .unwrap();
    assert!(messages[checkpoint].to_string().contains("OLD_INSTRUCTION"));
    let rules: Vec<_> = messages
        .iter()
        .filter_map(|msg| msg["content"].as_str())
        .filter(|text| text.starts_with("<kuku_project_instructions "))
        .collect();
    assert_eq!(rules.len(), 1);
    assert!(rules[0].contains(r#"state="removed""#));
    assert!(
        messages[checkpoint + 1..]
            .iter()
            .any(|m| m["content"] == rules[0])
    );
}

#[tokio::test]
async fn rejected_batch_keeps_unseen_rules_until_delivery_then_reopens_and_rediscovers_cold_scopes()
{
    const FIRST: &str = "ROOT_BEFORE_REJECTION";
    const SECOND: &str = "ROOT_DURING_REJECTION";
    const THIRD: &str = "ROOT_AT_MANUAL_CHECKPOINT";
    const SCOPES: usize = 6;
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let policy = root.join("AGENTS.md");
    fs::write(&policy, FIRST).unwrap();
    for index in 0..SCOPES {
        let dir = root.join(format!("work-{index}"));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("AGENTS.md"), format!("RULE_BODY_work-{index}")).unwrap();
        fs::write(dir.join("first.txt"), "First file.").unwrap();
        fs::write(dir.join("next.txt"), "Second file.").unwrap();
    }
    let (mut config, path) = options(&server, root, data.path());
    config.config.handoff.enabled = true;
    config
        .config
        .models
        .get_mut(&config.config.default_model)
        .unwrap()
        .context_window = Some(131_072);
    let session = Session::open(config.clone()).await.unwrap();
    let mut selected = agent();
    selected.tools = Some(vec!["read_file".into()]);
    session.create_agent("create", "main", selected).unwrap();
    let prior = server
        .mock_async(|when, then| {
            when.method(POST).path(&path);
            then.status(200)
                .body(response(json!({"content":EARLIER_REPLY}), "stop"));
        })
        .await;
    send_and_settle(
        &session,
        "prior",
        &"Completed earlier findings. ".repeat(480),
    )
    .await;
    prior.delete_async().await;

    // The provider rejects the first request containing the six rules. A
    // preparation alone must not make any of them eligible for eviction.
    fs::write(&policy, SECOND).unwrap();
    let proposal = propose_reads(
        &server,
        &path,
        "scan",
        |request| tool_count(request) == 0,
        (0..SCOPES).map(|n| format!("work-{n}/first.txt")),
    )
    .await;
    let rejection = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                !summary_request(request)
                    && tool_count(request) == SCOPES
                    && !request_body(request)
                        .to_string()
                        .contains("<kuku_checkpoint>")
                    && common::capture_http_request(request)
            });
            then.status(400).json_body(
                json!({"error":{"code":"context_length_exceeded","message":"overflow"}}),
            );
        })
        .await;
    let summary = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                summary_request(request) && common::capture_http_request(request)
            });
            then.status(200)
                .body(response(json!({"content":CHECKPOINT}), "stop"));
        })
        .await;
    let complete = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .body_contains("<kuku_checkpoint>")
                .matches(|request| {
                    !summary_request(request) && common::capture_http_request(request)
                });
            then.status(200)
                .body(response(json!({"content":"Finished."}), "stop"));
        })
        .await;
    send_and_settle(&session, "scan", "Read the six files.").await;
    proposal.assert_hits_async(1).await;
    proposal.delete_async().await;
    rejection.assert_hits_async(1).await;
    rejection.delete_async().await;
    complete.assert_hits_async(1).await;
    complete.delete_async().await;
    let requests = common::take_http_requests(&path);
    let [read, rejected, isolated, replacement] = requests.as_slice() else {
        panic!("expected a proposal, a rejected batch, its summary and a replacement");
    };
    assert_wire_prefix(read, rejected);
    assert!(rejected.to_string().contains(FIRST));
    assert_eq!(SCOPES, rejected.to_string().matches("RULE_BODY_").count());
    assert!(isolated.to_string().contains("<checkpoint_source>"));
    assert!(!isolated.to_string().contains("RULE_BODY_"));
    assert!(!isolated.to_string().contains(FIRST));
    assert!(!replacement.to_string().contains(FIRST));
    assert_eq!(1, replacement.to_string().matches(SECOND).count());
    assert_eq!(
        SCOPES,
        replacement.to_string().matches("RULE_BODY_").count()
    );

    // Use actual admission order. Independent reads can complete in any order.
    let events = EventStore::replay(session.events_path()).unwrap();
    let segment = &facts(&events, "runtime.compaction_finished", "main")[0]["segment"];
    let admitted = facts(&events, "runtime.context_admitted", "main");
    let scopes: Vec<_> = admitted
        .iter()
        .filter(|event| event["segment"] == *segment)
        .filter_map(|event| event["instructions"]["scope"].as_str())
        .filter(|scope| *scope != ".")
        .collect();
    assert_eq!(SCOPES, scopes.len());
    let oldest = scopes[0];
    let cold = scopes[1];
    let removed = scopes[SCOPES - 1];
    fs::remove_file(root.join(removed).join("AGENTS.md")).unwrap();
    // Revisit the oldest directory without changing its rules. Its activity
    // must outrank a newer notice even though there is no duplicate admission.
    let refresh = propose_reads(
        &server,
        &path,
        "refresh",
        |request| tool_count(request) == SCOPES,
        std::iter::once(format!("{oldest}/next.txt")),
    )
    .await;
    let updated = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                !summary_request(request)
                    && tool_count(request) == SCOPES + 1
                    && common::capture_http_request(request)
            });
            then.status(200)
                .body(response(json!({"content":"Reviewed."}), "stop"));
        })
        .await;
    send_and_settle(
        &session,
        "update",
        &"Review the completed scan. ".repeat(220),
    )
    .await;
    refresh.assert_hits_async(1).await;
    refresh.delete_async().await;
    updated.assert_hits_async(1).await;
    updated.delete_async().await;
    // No new Turn separates this edit from the manual checkpoint.
    fs::write(&policy, THIRD).unwrap();
    session.compact_command("manual", "main").unwrap();
    idle(&session, "main").await;
    assert_eq!(None, session.agent("main").unwrap().last_error);
    summary.assert_hits_async(2).await;
    let requests = common::take_http_requests(&path);
    let [update, refreshed, warm] = requests.as_slice() else {
        panic!("expected a directory revisit, its result and a manual summary");
    };
    assert_wire_prefix(replacement, update);
    assert_wire_prefix(update, refreshed);
    assert_eq!(
        1,
        refreshed
            .to_string()
            .matches(&format!("RULE_BODY_{oldest}"))
            .count()
    );
    assert!(!update.to_string().contains(THIRD));
    assert_wire_prefix(refreshed, warm);
    assert!(warm.to_string().contains("Review the completed scan."));
    assert!(warm.to_string().contains("RULE_BODY_"));
    assert!(warm.to_string().contains(SECOND));
    assert!(warm.to_string().contains(THIRD));
    config.session_id = Some(session.id().into());
    session.close().await.unwrap();

    let revisit = propose_reads(
        &server,
        &path,
        "revisit",
        |request| tool_count(request) == 0,
        std::iter::once(format!("{cold}/next.txt")),
    )
    .await;
    let finish = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                tool_count(request) == 1 && common::capture_http_request(request)
            });
            then.status(200)
                .body(response(json!({"content":"Revisited."}), "stop"));
        })
        .await;
    let reopened = Session::open(config).await.unwrap();
    send_and_settle(&reopened, "again", "Read one more file.").await;
    reopened.close().await.unwrap();
    revisit.assert_hits_async(1).await;
    finish.assert_hits_async(1).await;
    let requests = common::take_http_requests(&path);
    let [before, after] = requests.as_slice() else {
        panic!("expected one read and its follow-up");
    };
    let before_text = before.to_string();
    assert!(before_text.contains("<kuku_checkpoint>"));
    assert_eq!(1, before_text.matches(THIRD).count());
    for stale in [
        FIRST,
        SECOND,
        &format!("RULE_BODY_{cold}"),
        &format!("RULE_BODY_{removed}"),
    ] {
        assert!(!before_text.contains(stale), "unexpected rule {stale}");
    }
    assert!(before["messages"].as_array().unwrap().iter().any(|msg| {
        msg["content"].as_str().is_some_and(|text| {
            text.starts_with(&format!(
                r#"<kuku_project_instructions scope="{removed}" state="removed">"#
            ))
        })
    }));
    for scope in [oldest, scopes[2], scopes[3], scopes[4]] {
        assert_eq!(
            1,
            before_text.matches(&format!("RULE_BODY_{scope}")).count()
        );
    }
    let added = assert_wire_prefix(before, after);
    assert_eq!(
        1,
        serde_json::to_string(added)
            .unwrap()
            .matches(&format!("RULE_BODY_{cold}"))
            .count()
    );
}

#[tokio::test]
async fn a_deep_path_keeps_all_ancestors_across_compaction_and_reopen() {
    compact_nested_rules(false).await;
}

#[tokio::test]
async fn released_parent_waits_for_real_access_but_retained_child_still_refreshes() {
    compact_nested_rules(true).await;
}

async fn compact_nested_rules(tight_budget: bool) {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let mut leaf = root.to_owned();
    for name in ["a", "b", "c", "d", "e"] {
        leaf.push(name);
        fs::create_dir(&leaf).unwrap();
        // The parent fills the default per-file allowance. The other files
        // together exceed 32 KiB even without it.
        let bytes = if name == "a" { 256 * 1024 } else { 12 * 1024 };
        let marker = format!("ACTIVE_RULE_{name}");
        let rule = "x".repeat(bytes - marker.len()) + &marker;
        fs::write(leaf.join("AGENTS.md"), rule).unwrap();
        if name == "b" {
            // A failed companion read must not remove the valid rule at compaction.
            fs::write(leaf.join("GEMINI.md"), [0xff]).unwrap();
        }
    }
    fs::write(leaf.join("file"), "Contents.").unwrap();
    let (mut config, path) = options(&server, root, data.path());
    config.config.handoff.enabled = true;
    config
        .config
        .models
        .get_mut(&config.config.default_model)
        .unwrap()
        .context_window = Some(131_072);
    let mut selected = agent();
    selected.tools = Some(vec!["read_file".into()]);
    let session = Session::open(config.clone()).await.unwrap();
    session.create_agent("create", "main", selected).unwrap();
    let read = propose_reads(
        &server,
        &path,
        "read",
        |request| tool_count(request) == 0,
        std::iter::once("a/b/c/d/e/file".to_owned()),
    )
    .await;
    let summary = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(summary_request);
            then.status(200)
                .body(response(json!({"content":CHECKPOINT}), "stop"));
        })
        .await;
    let finish = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                !summary_request(request) && common::capture_http_request(request)
            });
            then.status(200)
                .body(response(json!({"content":"Completed."}), "stop"));
        })
        .await;
    send_and_settle(&session, "start", &"Read this file carefully. ".repeat(500)).await;
    read.delete_async().await;
    let initial = common::take_http_requests(&path);
    assert_eq!(
        initial
            .last()
            .unwrap()
            .to_string()
            .matches("ACTIVE_RULE_")
            .count(),
        5
    );
    if tight_budget {
        session
            .set_context_limit("tight", "main", false, std::num::NonZeroU32::new(32_000))
            .unwrap();
    }
    session.compact_command("compact", "main").unwrap();
    idle(&session, "main").await;
    summary.assert_hits_async(1).await;
    if tight_budget {
        session
            .set_context_limit("restore", "main", false, None)
            .unwrap();
    }
    config.session_id = Some(session.id().into());
    session.close().await.unwrap();

    fs::write(leaf.join("AGENTS.md"), "NEW_CHILD").unwrap();
    let reopened = Session::open(config).await.unwrap();
    send_and_settle(&reopened, "next", "Continue.").await;
    let continuation = common::take_http_requests(&path);
    let before = continuation.last().unwrap();
    let content = before.to_string();
    assert!(content.contains("<kuku_checkpoint>"));
    assert!(content.contains("NEW_CHILD"));
    assert_eq!(content.contains("ACTIVE_RULE_a"), !tight_budget);
    for name in ["b", "c", "d"] {
        assert_eq!(content.matches(&format!("ACTIVE_RULE_{name}")).count(), 1);
    }
    finish.delete_async().await;
    let revisit = propose_reads(
        &server,
        &path,
        "visit",
        |request| tool_count(request) == 0,
        std::iter::once("a/b/c/d/e/file".to_owned()),
    )
    .await;
    let complete = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"content":"Done."}), "stop"));
        })
        .await;
    send_and_settle(&reopened, "revisit", "Read the file again.").await;
    reopened.close().await.unwrap();
    revisit.assert_hits_async(1).await;
    complete.assert_hits_async(1).await;
    let after = common::take_http_requests(&path);
    assert_eq!(after.len(), 2);
    assert_eq!(
        after[0].to_string().contains("ACTIVE_RULE_a"),
        !tight_budget
    );
    let appended = assert_wire_prefix(&after[0], &after[1]);
    assert_eq!(
        serde_json::to_string(appended)
            .unwrap()
            .matches("ACTIVE_RULE_a")
            .count(),
        usize::from(tight_budget)
    );
}

#[tokio::test]
async fn manual_checkpoint_skips_an_interrupted_first_turn_even_when_obsolete_rules_would_shrink_it()
 {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let policy = workspace.path().join("AGENTS.md");
    fs::write(&policy, "Original project constraints. ".repeat(200)).unwrap();
    fs::write(workspace.path().join("file.txt"), "Confirmed.").unwrap();
    let (config, path) = options(&server, workspace.path(), data.path());
    let session = Session::open(config).await.unwrap();
    let mut selected = agent();
    selected.tools = Some(vec!["read_file".into()]);
    session.create_agent("create", "main", selected).unwrap();
    let read = propose_reads(
        &server,
        &path,
        "read",
        |request| tool_count(request) == 0,
        std::iter::once("file.txt".to_owned()),
    )
    .await;
    let failure = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(|request| tool_count(request) == 1);
            then.status(400).body("interrupted after the read");
        })
        .await;
    session
        .send(Input::new("first", "main", "Inspect the file."))
        .unwrap();
    assert_eq!(
        AgentStatus::Interrupted,
        session.wait_for_agent("main").await.unwrap().status
    );
    read.assert_hits_async(1).await;
    failure.assert_hits_async(1).await;
    read.delete_async().await;
    failure.delete_async().await;

    // The only response belongs to the interrupted Turn. A large saving
    // from removing the old rules must not trigger an empty model request.
    fs::remove_file(policy).unwrap();
    let summary = server
        .mock_async(|when, then| {
            when.method(POST).path(&path);
            then.status(200)
                .body(response(json!({"content":CHECKPOINT}), "stop"));
        })
        .await;
    session.compact_command("compact", "main").unwrap();
    let state = session.wait_for_agent("main").await.unwrap();
    assert_eq!(AgentStatus::Interrupted, state.status);
    assert!(state.last_error.is_some());
    summary.assert_hits_async(0).await;
    let events = EventStore::replay(session.events_path()).unwrap();
    assert!(facts(&events, "runtime.compaction_started", "main").is_empty());
    assert_eq!(1, facts(&events, "runtime.context_segment", "main").len());
    session.close().await.unwrap();
    assert!(
        common::take_http_requests(&path)
            .iter()
            .any(|body| body.to_string().contains("Original project constraints."))
    );
}

#[tokio::test]
async fn manual_checkpoint_after_interruption_keeps_the_input_and_only_the_pending_removal() {
    const ORIGINAL: &str = "ORIGINAL_ROOT_VERSION";
    const INTERRUPTED: &str = "INTERRUPTED_ROOT_VERSION";
    const ACTIVE: &str = "Keep this interrupted request outside the summary.";
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let policy = workspace.path().join("AGENTS.md");
    fs::write(&policy, ORIGINAL).unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    let session = Session::open(config.clone()).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    let prior = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).body_contains(ORIGINAL);
            then.status(200)
                .body(response(json!({"content":EARLIER_REPLY}), "stop"));
        })
        .await;
    send_and_settle(&session, "complete", &"Earlier work. ".repeat(480)).await;
    prior.assert_hits_async(1).await;
    prior.delete_async().await;
    fs::write(&policy, INTERRUPTED).unwrap();
    let failure = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).body_contains(INTERRUPTED);
            then.status(400).body("provider unavailable");
        })
        .await;
    session.send(Input::new("failed", "main", ACTIVE)).unwrap();
    assert_eq!(
        AgentStatus::Interrupted,
        session.wait_for_agent("main").await.unwrap().status
    );
    failure.assert_hits_async(1).await;
    failure.delete_async().await;

    // The most recent rule belongs to the interrupted tail. A blanket copy
    // of that tail would wrongly reinstate it after the external deletion.
    fs::remove_file(&policy).unwrap();
    let summary = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                summary_request(request) && common::capture_http_request(request)
            });
            then.status(200)
                .body(response(json!({"content":CHECKPOINT}), "stop"));
        })
        .await;
    session.compact_command("manual", "main").unwrap();
    let state = session.wait_for_agent("main").await.unwrap();
    assert_eq!(AgentStatus::Interrupted, state.status);
    assert_eq!(None, state.last_error);
    summary.assert_hits_async(1).await;
    config.session_id = Some(session.id().into());
    let events = EventStore::replay(session.events_path()).unwrap();
    session.close().await.unwrap();
    let segment = &facts(&events, "runtime.compaction_finished", "main")[0]["segment"];
    let rules: Vec<_> = facts(&events, "runtime.context_admitted", "main")
        .into_iter()
        .filter(|event| event["segment"] == *segment && event["origin"] == "project_instructions")
        .collect();
    assert_eq!(1, rules.len());
    assert_eq!(".", rules[0]["instructions"]["scope"]);
    assert_eq!("removed", rules[0]["instructions"]["state"]);

    let retry = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .body_contains("<kuku_checkpoint>")
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"content":"Resumed."}), "stop"));
        })
        .await;
    let reopened = Session::open(config).await.unwrap();
    reopened.advance("main").unwrap();
    idle(&reopened, "main").await;
    reopened.close().await.unwrap();
    retry.assert_hits_async(1).await;
    let requests = common::take_http_requests(&path);
    let [summary, resumed] = requests.as_slice() else {
        panic!("expected a manual summary and one retry");
    };
    assert!(summary.to_string().contains(EARLIER_REPLY));
    assert!(!summary.to_string().contains(ACTIVE));
    assert_eq!(1, resumed.to_string().matches(ACTIVE).count());
    assert!(summary.to_string().contains(ORIGINAL));
    assert!(!summary.to_string().contains(INTERRUPTED));
    let text = resumed.to_string();
    assert!(!text.contains(ORIGINAL) && !text.contains(INTERRUPTED));
}
