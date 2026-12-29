use super::*;
use kuku::{Error, OutputRead};

const BRIEF: &str = "Use the release report format.";
const CHECKLIST: &str = "Verify the checksum before delivery.";
const REQUEST: &str = "Prepare the final parser report.";

#[derive(Debug, Default)]
struct Reports {
    executed: Mutex<Vec<String>>,
}

impl ToolAuthorizer for Reports {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        Ok(
            if action.tool.name == "save_report" && action.args["phase"] == "publish" {
                AuthorizationDecision::Defer
            } else {
                AuthorizationDecision::Allow
            },
        )
    }
}

impl ToolAdapter for Reports {
    fn definition(&self) -> ToolSpec {
        let mut spec = ToolSpec::new(
            "save_report",
            "Stage or publish the report.",
            json!({"type":"object","properties":{"phase":{"type":"string"}},"required":["phase"]}),
            ToolAccess::Write,
        );
        spec.max_result_bytes = 1024;
        spec
    }

    fn execute(
        &self,
        action: ToolAuthorization,
        _: ToolCancellation,
    ) -> AdapterFuture<'_, ToolOutput> {
        assert_eq!(action.args["phase"], action.tool_call_id);
        self.executed
            .lock()
            .unwrap()
            .push(action.tool_call_id.clone());
        Box::pin(async move {
            Ok(if action.tool_call_id == "stage" {
                ToolOutput::success(format!("Staged report\n{}END_OF_REPORT", "x".repeat(4096)))
            } else {
                ToolOutput::success("Report published.")
            })
        })
    }
}

fn assert_prefix(before: &ModelRequest, after: &ModelRequest) {
    assert_eq!(after.body["tools"], before.body["tools"]);
    assert!(
        after.body["messages"]
            .as_array()
            .unwrap()
            .starts_with(before.body["messages"].as_array().unwrap())
    );
}

fn staged_report(session: &Session) -> (String, String) {
    let (output, preview) = session
        .events(0, 128)
        .unwrap()
        .into_iter()
        .find_map(|event| match event.payload {
            EventPayload::ToolResult {
                tool_call_id,
                model_content,
                truncated: true,
                structured: Some(data),
                ..
            } if tool_call_id == "stage" => Some((
                data["output_id"].as_str().unwrap().to_owned(),
                model_content,
            )),
            _ => None,
        })
        .expect("staged report with a retained output");
    assert!(
        session
            .read_output(&output, &OutputRead::default())
            .unwrap()
            .segments
            .iter()
            .any(|part| part.text.contains("END_OF_REPORT"))
    );
    assert!(preview.contains(&output));
    assert!(!preview.contains("END_OF_REPORT"));
    (output, preview)
}

#[tokio::test]
async fn events_jsonl_alone_restores_a_waiting_batch_and_an_independent_review() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join(".fixture");
    for (name, body) in [("brief", BRIEF), ("checklist", CHECKLIST)] {
        let dir = project.join("skills").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Project {name}.\n---\n{body}\n"),
        )
        .unwrap();
    }
    // Each open gets a fresh model channel, tool and host. Only the workspace is shared.
    let setup = |data: &tempfile::TempDir| {
        let (mut options, calls) = options(&root);
        options.data_dir = data.path().to_owned();
        options.config.discovery.auto_discover = false;
        options.config.discovery.extra_project_paths = vec![project.clone()];
        let reports = Arc::new(Reports::default());
        options.authorizer = reports.clone();
        options.tools.push(reports.clone());
        (options, calls, reports)
    };
    let original = tempfile::tempdir().unwrap();
    let (settings, mut calls, reports) = setup(&original);
    let session = Session::open(settings).await.unwrap();
    session
        .create_agent(
            "create",
            "main",
            AgentConfig {
                tools: Some(vec![
                    "delegate".into(),
                    "save_report".into(),
                    "use_skill".into(),
                ]),
                ..Default::default()
            },
        )
        .unwrap();
    let work = session
        .send(Input {
            bootstrap_skill: Some("brief".into()),
            ..Input::new("report", "main", REQUEST)
        })
        .unwrap();
    let (first, propose) = next(&mut calls, "main").await;
    let turn = first.turn;
    let first_body = first.body["messages"].to_string();
    assert!(first_body.contains(REQUEST) && first_body.contains(BRIEF));
    assert!(!first_body.contains(CHECKLIST));
    propose
        .send(Reply::Batch(vec![
            (
                "assign",
                "delegate",
                json!({"name":"reviewer","task":TASK,"tools":[]}),
            ),
            ("stage", "save_report", json!({"phase":"stage"})),
            ("publish", "save_report", json!({"phase":"publish"})),
        ]))
        .unwrap();

    let (review, reply) = next(&mut calls, "reviewer").await;
    let review_body = review.body["messages"].to_string();
    assert!(review_body.contains(TASK));
    assert!(!review_body.contains(REQUEST) && !review_body.contains(BRIEF));
    let assignment = session.agent("reviewer").unwrap().assignment.unwrap();
    let delegated = session.receipt(&assignment.request).unwrap().unwrap();
    assert_eq!(wait(&session, &work).await, InputOutcome::Waiting { turn });
    let approvals = session.pending_approvals();
    assert_eq!(approvals.len(), 1);
    let approval = &approvals[0].request;
    assert_eq!(approval.tool_call_id, "publish");
    let (output, preview) = staged_report(&session);

    // Settle the child while the original Turn still needs approval.
    reply.send(Reply::Text(FINDING)).unwrap();
    assert_eq!(
        wait(&session, &delegated).await,
        completed(review.turn, FINDING)
    );
    let inbox = session.pending_inputs("main").unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(
        inbox[0].input.source,
        InputSource::Result {
            agent: "reviewer".into(),
            request: assignment.request,
            status: DelegationStatus::Completed,
        }
    );
    let result = &inbox[0].receipt;

    let destination = tempfile::tempdir().unwrap();
    let journal =
        kuku::session::session_events_path(destination.path(), root.path(), session.id()).unwrap();
    let source = session.events_path().to_owned();
    session.close().await.unwrap();
    drop(session);
    assert_eq!(*reports.executed.lock().unwrap(), ["stage"]);
    assert!(calls.try_recv().is_err());
    fs::create_dir_all(journal.parent().unwrap()).unwrap();
    fs::copy(&source, &journal).unwrap();
    original.close().unwrap();
    fs::remove_dir_all(&project).unwrap();

    let (settings, mut calls, reports) = setup(&destination);
    let restored = Session::open(settings).await.unwrap();
    assert_eq!(restored.events_path(), journal.canonicalize().unwrap());
    assert!(restored.active_executions().is_empty());
    assert!(calls.try_recv().is_err());
    assert!(reports.executed.lock().unwrap().is_empty());
    assert_eq!(restored.agent("reviewer").unwrap().turn, Some(review.turn));
    assert_eq!(
        restored.agent("main").unwrap().pending_delegations[&delegated.command_id],
        "reviewer"
    );
    assert_eq!(restored.pending_approvals(), approvals);
    assert_eq!(restored.pending_inputs("main").unwrap(), inbox);
    for receipt in [&work, &delegated, result] {
        assert_eq!(
            restored.receipt(&receipt.command_id).unwrap().as_ref(),
            Some(receipt)
        );
    }
    assert_eq!(
        restored.input_outcome(&work).unwrap(),
        InputOutcome::Waiting { turn }
    );
    assert_eq!(
        restored.input_outcome(&delegated).unwrap(),
        completed(review.turn, FINDING)
    );
    assert_eq!(
        restored.input_outcome(result).unwrap(),
        InputOutcome::Queued
    );
    assert!(
        matches!(restored.read_output(&output, &OutputRead::default()),
        Err(Error::OutputUnavailable(id)) if id == output)
    );

    restored
        .reply_permission("approve", "main", &approval.id, true)
        .unwrap();
    let (resumed, load) = next(&mut calls, "main").await;
    assert_eq!(resumed.turn, turn);
    assert_prefix(&first, &resumed);
    let messages = resumed.body["messages"].as_array().unwrap();
    let stage = messages
        .iter()
        .find(|m| m["tool_call_id"] == "stage")
        .unwrap();
    assert_eq!(stage["content"], preview);
    let resumed_body = resumed.body["messages"].to_string();
    assert!(resumed_body.contains(FINDING));
    assert!(!resumed_body.contains(CHECKLIST));
    assert!(!resumed_body.contains("Removed: checklist"));

    // Only the catalog held the checklist instructions when we moved the journal.
    load.send(Reply::Batch(vec![
        ("reuse", "use_skill", json!({"skill_name":"brief"})),
        ("load", "use_skill", json!({"skill_name":"checklist"})),
    ]))
    .unwrap();
    let (checked, finish) = next(&mut calls, "main").await;
    assert_eq!(checked.turn, turn);
    assert_prefix(&resumed, &checked);
    assert!(checked.body["messages"].to_string().contains(CHECKLIST));
    finish.send(Reply::Text("Report ready.")).unwrap();
    assert_eq!(
        wait(&restored, &work).await,
        completed(turn, "Report ready.")
    );
    assert_eq!(
        restored.input_outcome(result).unwrap(),
        completed(turn, "Report ready.")
    );

    let followup = restored
        .send(Input::new("later", "main", "Summarize the report."))
        .unwrap();
    let (later, reply) = next(&mut calls, "main").await;
    assert_ne!(later.turn, turn);
    assert_prefix(&checked, &later);
    let body = later.body["messages"].to_string();
    for text in [
        REQUEST,
        BRIEF,
        CHECKLIST,
        FINDING,
        "Report ready.",
        "Summarize the report.",
    ] {
        assert_eq!(body.matches(text).count(), 1, "{text}");
    }
    assert!(body.contains("Removed: checklist"));
    reply.send(Reply::Text("Done.")).unwrap();
    assert_eq!(
        wait(&restored, &followup).await,
        completed(later.turn, "Done.")
    );
    assert_eq!(*reports.executed.lock().unwrap(), ["publish"]);
    assert!(restored.pending_approvals().is_empty());
    assert!(restored.pending_inputs("main").unwrap().is_empty());
    let events = restored.events(0, 256).unwrap();
    let settlements: Vec<_> = events
        .iter()
        .filter_map(|event| event.payload.completed_turn())
        .collect();
    assert_eq!(
        settlements,
        [
            ("reviewer", review.turn),
            ("main", turn),
            ("main", later.turn)
        ]
    );
    let admissions: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::MessageUser {
                delivery: entry, ..
            } => Some(entry.command_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        admissions,
        [
            "report",
            delegated.command_id.as_str(),
            result.command_id.as_str(),
            "later"
        ]
    );
    let results: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ToolResult {
                tool_call_id,
                status,
                structured,
                ..
            } => {
                assert_eq!(status, "ok", "{tool_call_id}");
                if tool_call_id == "reuse" {
                    assert_eq!(structured.as_ref().unwrap()["reused"], true);
                }
                Some(tool_call_id.as_str())
            }
            _ => None,
        })
        .collect();
    assert_eq!(results, ["assign", "stage", "publish", "reuse", "load"]);
    restored.close().await.unwrap();
    assert!(calls.try_recv().is_err());
}
