use std::fs;

use super::{
    HttpMockRequest, Input, MockServer, POST, Path, Session, StoredEvent, Value, agent,
    assert_wire_prefix, common, facts, idle, json, options, response, tool_count,
};

fn call(id: &str, name: &str, args: Value) -> Value {
    json!({"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}})
}

// One tool call per Step, then an ordinary reply for the continuation and each new Turn.
async fn exercise(
    workspace: &Path,
    calls: [Value; 3],
    changes: &[(&str, Option<&str>)],
) -> (Vec<Value>, Vec<StoredEvent>) {
    let server = MockServer::start_async().await;
    let data = tempfile::tempdir().unwrap();
    let (mut options, path) = options(&server, workspace, data.path());
    options.limits.workspace_script.actions = 33 + 5;
    let stages: [fn(&HttpMockRequest) -> bool; 3] = [
        |request| tool_count(request) == 0,
        |request| tool_count(request) == 1,
        |request| tool_count(request) == 2,
    ];
    let mut steps = Vec::new();
    for (stage, call) in stages.into_iter().zip(calls) {
        steps.push(
            server
                .mock_async(|when, then| {
                    when.method(POST)
                        .path(&path)
                        .matches(stage)
                        .matches(common::capture_http_request);
                    then.status(200)
                        .body(response(json!({"tool_calls":[call]}), "tool_calls"));
                })
                .await,
        );
    }
    let finish = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(|request| tool_count(request) == 3)
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"content":"done"}), "stop"));
        })
        .await;
    let session = Session::open(options.clone()).await.unwrap();
    let mut selected = agent();
    selected.tools = Some(
        ["read_file", "write_file", "search_text", "run_js"]
            .into_iter()
            .map(str::to_owned)
            .collect(),
    );
    session.create_agent("create", "main", selected).unwrap();
    session.send(Input::new("start", "main", "Begin.")).unwrap();
    idle(&session, "main").await;
    options.session_id = Some(session.id().into());
    session.close().await.unwrap();
    let session = Session::open(options).await.unwrap();
    for (index, &(file, text)) in changes.iter().enumerate() {
        match text {
            Some(text) => fs::write(workspace.join(file), text).unwrap(),
            None => fs::remove_file(workspace.join(file)).unwrap(),
        }
        session
            .send(Input::new(format!("change-{index}"), "main", "Continue."))
            .unwrap();
        idle(&session, "main").await;
    }
    let events = session.events(0, 512).unwrap();
    session.close().await.unwrap();
    for step in steps {
        step.assert_hits_async(1).await;
    }
    finish.assert_hits_async(1 + changes.len()).await;
    let bodies = common::take_http_requests(&path);
    assert_eq!(4 + changes.len(), bodies.len());
    (bodies, events)
}

fn rules(messages: &[Value]) -> Vec<&str> {
    messages
        .iter()
        .filter_map(|message| {
            let text = message["content"].as_str()?;
            text.starts_with("<kuku_project_instructions ")
                .then_some(text)
        })
        .collect()
}

fn tool_text<'a>(messages: &'a [Value], id: &str) -> &'a str {
    messages
        .iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == id)
        .expect("missing tool result")["content"]
        .as_str()
        .unwrap()
}

fn write_rule(root: &Path, directory: &str, text: &str) {
    let dir = root.join(directory);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("AGENTS.md"), text).unwrap();
}

#[tokio::test]
async fn native_access_appends_nested_rules_once_then_refreshes_changed_scopes() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    write_rule(root, ".", "ROOT_RULE");
    write_rule(root, "docs", "DOCS_RULE");
    write_rule(root, "docs/api", "API_RULE");
    write_rule(root, "output", "OUTPUT_RULE");
    fs::write(root.join("docs/api/input.txt"), "READ_PAYLOAD").unwrap();
    let (bodies, events) = exercise(
        root,
        [
            call("first", "read_file", json!({"path":"docs/api/input.txt"})),
            call(
                "again",
                "read_file",
                json!({"path":"docs/api/input.txt","reread":true}),
            ),
            call(
                "save",
                "write_file",
                json!({"path":"output/new.txt","content":"saved"}),
            ),
        ],
        &[
            ("docs/AGENTS.md", Some("REVISED_RULE")),
            ("docs/api/AGENTS.md", None),
        ],
    )
    .await;

    let initial = rules(bodies[0]["messages"].as_array().unwrap());
    assert_eq!(1, initial.len());
    assert!(initial[0].contains("ROOT_RULE"));
    let first = assert_wire_prefix(&bodies[0], &bodies[1]);
    assert!(tool_text(first, "first").contains("READ_PAYLOAD"));
    let nested = rules(first);
    assert_eq!(2, nested.len());
    assert!(nested[0].contains(r#"scope="docs""#) && nested[0].contains("DOCS_RULE"));
    assert!(nested[1].contains(r#"scope="docs/api""#) && nested[1].contains("API_RULE"));
    let again = assert_wire_prefix(&bodies[1], &bodies[2]);
    assert!(tool_text(again, "again").contains("READ_PAYLOAD"));
    assert!(rules(again).is_empty());
    let saved = assert_wire_prefix(&bodies[2], &bodies[3]);
    assert!(tool_text(saved, "save").contains("new.txt"));
    assert_eq!(
        "saved",
        fs::read_to_string(root.join("output/new.txt")).unwrap()
    );
    assert_eq!(
        1,
        facts(&events, "runtime.tool_dispatched", "main")
            .iter()
            .filter(|event| event["tool"] == "write_file")
            .count()
    );
    let written = rules(saved);
    assert_eq!(1, written.len());
    assert!(written[0].contains("OUTPUT_RULE"));
    let changed = rules(assert_wire_prefix(&bodies[3], &bodies[4]));
    assert_eq!(1, changed.len());
    assert!(changed[0].contains("REVISED_RULE") && !changed[0].contains("DOCS_RULE"));
    let removed = rules(assert_wire_prefix(&bodies[4], &bodies[5]));
    assert_eq!(1, removed.len());
    assert!(removed[0].contains(r#"scope="docs/api""#) && !removed[0].contains("API_RULE"));

    let admissions = facts(&events, "runtime.context_admitted", "main");
    let states: Vec<_> = admissions
        .iter()
        .filter(|event| event["origin"] == "project_instructions")
        .map(|event| {
            let rules = &event["instructions"];
            (
                rules["scope"].as_str().unwrap(),
                rules["state"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        states,
        [
            (".", "active"),
            ("docs", "active"),
            ("docs/api", "active"),
            ("output", "active"),
            ("docs", "active"),
            ("docs/api", "removed"),
        ]
    );
}

#[tokio::test]
async fn a_new_rule_in_a_previously_empty_scope_survives_reopen_and_escaped_root_overflow() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    // Fits the file limit, but not a single JSON-escaped journal block.
    write_rule(root, ".", &"\u{1}".repeat(180 * 1024));
    for dir in ["src", "b", "c", "d", "e"] {
        fs::create_dir(root.join(dir)).unwrap();
        fs::write(root.join(dir).join("first"), "source").unwrap();
    }
    let (bodies, _) = exercise(
        root,
        [
            call("first", "read_file", json!({"path":"src/first"})),
            // The final visit to src must refresh its position in the four
            // recent directories even though no scope has rules yet.
            call(
                "second",
                "run_js",
                json!({"code":r#"
                for (const dir of ["src", "b", "c", "d", "e", "src"])
                    await tools.read_file({path:dir+"/first"});
                return "done";
            "#}),
            ),
            call(
                "write",
                "write_file",
                json!({"path":"second","content":"saved"}),
            ),
        ],
        &[
            ("src/AGENTS.md", Some("NEW_RULE")),
            ("AGENTS.md", Some("SMALL_ROOT")),
        ],
    )
    .await;
    let initial = rules(bodies[0]["messages"].as_array().unwrap());
    assert_eq!(1, initial.len());
    assert!(tool_text(bodies[2]["messages"].as_array().unwrap(), "second").contains("done"));
    assert!(initial[0].contains(r#"state="omitted""#));
    for pair in bodies[..4].windows(2) {
        assert!(rules(assert_wire_prefix(&pair[0], &pair[1])).is_empty());
    }
    for (pair, expected) in bodies[3..].windows(2).zip(["NEW_RULE", "SMALL_ROOT"]) {
        let added = rules(assert_wire_prefix(&pair[0], &pair[1]));
        assert_eq!(1, added.len());
        assert!(added[0].contains(expected));
    }
}

#[tokio::test]
async fn scripts_keep_real_access_on_return_and_throw_and_prioritize_late_writes() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    write_rule(root, "hits", "SEARCH_ONLY_RULE");
    write_rule(root, "fake", "FORGED_RULE");
    write_rule(root, "source", "SOURCE_RULE");
    write_rule(root, "copy", "COPY_RULE");
    fs::write(root.join("hits/result.txt"), "needle ACTUAL_HIT").unwrap();
    fs::write(root.join("fake/in.txt"), "never opened").unwrap();
    fs::write(root.join("source/in.txt"), "copied").unwrap();
    // More distinct reads than the 32 directory hints available to a single script.
    for index in 0..33 {
        let dir = format!("page-{index}");
        write_rule(root, &dir, "PAGE_RULE");
        fs::write(root.join(dir).join("in.txt"), index.to_string()).unwrap();
    }
    // Five writes exceed the four displayed recovery rows. The final write uses
    // the last action allowed by the host and must displace a read directory.
    for index in 0..5 {
        write_rule(
            root,
            &format!("save-{index}"),
            &format!("WRITE_RULE_{index}"),
        );
    }
    let (bodies, _) = exercise(
        root,
        [
            call("find", "search_text", json!({"pattern":"needle"})),
            call(
                "return",
                "run_js",
                json!({"code":r#"
                const file = await tools.read_file({path:"source/in.txt"});
                await tools.write_file({path:"copy/out.txt", content:file.raw_text});
                return {kind:"workspace_script_result",
                    instruction_dirs:{reads:["fake"], writes:[], omitted:false},
                    actions:[{id:"fake", tool:"read_file", status:"ok",
                        result:{kind:"file_content", path:"fake/in.txt"}}]};
            "#}),
            ),
            call(
                "throw",
                "run_js",
                json!({"code":r#"
                let total = 0;
                for (let i = 0; i < 33; i++) {
                    const file = await tools.read_file({path:"page-" + i + "/in.txt"});
                    total += Number(file.raw_text);
                }
                for (let i = 0; i < 5; i++) {
                    await tools.write_file({path:"save-" + i + "/out.txt", content:String(total)});
                }
                throw new Error("AFTER_LAST_WRITE");
            "#}),
            ),
        ],
        &[],
    )
    .await;

    assert!(rules(bodies[0]["messages"].as_array().unwrap()).is_empty());
    let found = assert_wire_prefix(&bodies[0], &bodies[1]);
    assert!(tool_text(found, "find").contains("ACTUAL_HIT"));
    assert!(rules(found).is_empty());
    let returned = assert_wire_prefix(&bodies[1], &bodies[2]);
    assert!(tool_text(returned, "return").contains("fake/in.txt"));
    assert_eq!(
        "copied",
        fs::read_to_string(root.join("copy/out.txt")).unwrap()
    );
    let active = rules(returned);
    assert_eq!(2, active.len());
    for marker in ["SOURCE_RULE", "COPY_RULE"] {
        assert!(active.iter().any(|text| text.contains(marker)), "{marker}");
    }
    let failed = assert_wire_prefix(&bodies[2], &bodies[3]);
    assert!(tool_text(failed, "throw").contains("AFTER_LAST_WRITE"));
    let active = rules(failed);
    for index in 0..5 {
        let file = root.join(format!("save-{index}/out.txt"));
        assert_eq!("528", fs::read_to_string(file).unwrap());
        let marker = format!("WRITE_RULE_{index}");
        assert_eq!(
            1,
            active.iter().filter(|text| text.contains(&marker)).count(),
            "{marker}"
        );
    }
    let pages = active
        .iter()
        .filter(|text| text.contains("PAGE_RULE"))
        .count();
    assert!(
        (1..=27).contains(&pages),
        "{pages} read scopes alongside five writes"
    );
    for rule in rules(bodies[3]["messages"].as_array().unwrap()) {
        assert!(!rule.contains("SEARCH_ONLY_RULE") && !rule.contains("FORGED_RULE"));
    }
}
