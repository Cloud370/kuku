use super::*;

const IDS: [&str; 20] = [
    "t00", "t01", "t02", "t03", "t04", "t05", "t06", "t07", "t08", "t09", "t10", "t11", "t12",
    "t13", "t14", "t15", "t16", "t17", "t18", "t19",
];

#[derive(Debug)]
struct LargeResult;

impl ToolAdapter for LargeResult {
    fn definition(&self) -> ToolSpec {
        let mut spec = ToolSpec::new(
            "report",
            "Read a report.",
            json!({"type":"object"}),
            ToolAccess::Read,
        );
        spec.max_result_bytes = 65_536;
        spec
    }

    fn execute(
        &self,
        action: ToolAuthorization,
        _: ToolCancellation,
    ) -> AdapterFuture<'_, ToolOutput> {
        Box::pin(async move { Ok(ToolOutput::success(action.tool_call_id.repeat(20_000))) })
    }
}

#[tokio::test]
async fn large_result_group_keeps_native_pairs_and_prefix_across_steps_and_reopen() {
    let root = tempfile::tempdir().unwrap();
    let (mut options, mut calls) = options(&root);
    common::set_test_model(&mut options.config, "openai", "fixture").context_window =
        Some(1_048_576);
    options.limits.max_preview_bytes = 65_536;
    // Keep all 20 results so this group must span multiple journal records.
    options.limits.max_batch_evidence_bytes = 2 * 1024 * 1024;
    options.tools.push(Arc::new(LargeResult));
    options.authorizer = Arc::new(Host::default());
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent(
            "create",
            "main",
            AgentConfig {
                tools: Some(vec!["report".into()]),
                no_skills: true,
                ..Default::default()
            },
        )
        .unwrap();
    session
        .set_context_limit("limit", "main", false, std::num::NonZeroU32::new(512_000))
        .unwrap();
    let receipt = session
        .send(Input::new("reports", "main", "Inspect the reports."))
        .unwrap();
    let (_, propose) = next(&mut calls, "main").await;
    propose
        .send(Reply::Batch(IDS.map(|id| (id, "report", json!({}))).into()))
        .unwrap();
    let (batch, more) = next(&mut calls, "main").await;
    assert!(
        EventStore::replay(session.events_path())
            .unwrap()
            .iter()
            .any(|event| {
                matches!(&event.payload, EventPayload::Unknown(value)
            if value["kind"] == "runtime.context_admitted"
                && value["block_count"] == IDS.len()
                && value["block_offset"].as_u64().is_some_and(|offset| offset > 0))
            })
    );
    let messages = batch.body["messages"].as_array().unwrap();
    let assistant = messages
        .iter()
        .position(|message| message["tool_calls"].is_array())
        .unwrap();
    let proposals = messages[assistant]["tool_calls"].as_array().unwrap();
    assert_eq!(proposals.len(), IDS.len());
    assert_eq!(
        messages
            .iter()
            .filter(|message| message["role"] == "tool")
            .count(),
        IDS.len()
    );
    for (index, id) in IDS.into_iter().enumerate() {
        assert_eq!(proposals[index]["id"], id);
        let result = &messages[assistant + 1 + index];
        assert_eq!(result["role"], "tool");
        assert_eq!(result["tool_call_id"], id);
        assert!(
            result["content"]
                .as_str()
                .unwrap()
                .starts_with(&id.repeat(20_000))
        );
    }
    more.send(Reply::Batch(vec![("t20", "report", json!({}))]))
        .unwrap();
    let (hot, finish) = next(&mut calls, "main").await;
    assert!(
        hot.body["messages"]
            .as_array()
            .unwrap()
            .starts_with(messages)
    );
    finish.send(Reply::Text("Inspected.")).unwrap();
    assert_eq!(
        wait(&session, &receipt).await,
        completed(hot.turn, "Inspected.")
    );
    session.close().await.unwrap();
    drop(session);

    let reopened = Session::open(options).await.unwrap();
    let receipt = reopened
        .send(Input::new("follow-up", "main", "Summarize."))
        .unwrap();
    let (cold, finish) = next(&mut calls, "main").await;
    let restored = cold.body["messages"].as_array().unwrap();
    assert!(restored.starts_with(hot.body["messages"].as_array().unwrap()));
    assert_eq!(
        restored
            .iter()
            .filter(|message| message["role"] == "tool")
            .count(),
        IDS.len() + 1
    );
    finish.send(Reply::Text("Summary.")).unwrap();
    assert_eq!(
        wait(&reopened, &receipt).await,
        completed(cold.turn, "Summary.")
    );
    reopened.close().await.unwrap();
}
