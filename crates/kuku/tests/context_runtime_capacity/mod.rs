use std::time::Duration;

mod authorization;
mod budgets;
mod retry;
mod scoped_rules;
use super::{HttpMockRequest, MockServer, POST, agent, common, facts, idle, options, response};
use kuku::event::{EventPayload, EventStore};
use kuku::{Activation, AgentStatus, Input, Session};
use serde_json::{Value, json};

const WIRE_LIMIT: usize = 48 * 1024;
const EARLIER_REPLY: &str = "Previously delivered response.";
const CHECKPOINT: &str = "## Delivered and verified\nThe earlier response was delivered.\n## Work in progress\nResume the scan if still open.";

fn request_body(request: &HttpMockRequest) -> Value {
    serde_json::from_slice(request.body.as_deref().unwrap()).unwrap()
}

fn last_user(body: &Value) -> Option<&str> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|entry| entry["role"] == "user")?["content"]
        .as_str()
}

#[tokio::test]
async fn provider_context_rejection_resumes_the_turn_without_repeating_a_write() {
    context_rejection(OverflowCase::Continue).await;
}

#[tokio::test]
async fn another_context_rejection_after_compaction_stops_the_turn() {
    context_rejection(OverflowCase::RejectedAgain).await;
}

#[tokio::test]
async fn context_rejection_keeps_budget_for_a_replacement_before_attempting_compaction() {
    context_rejection(OverflowCase::NoBudget).await;
}

#[tokio::test]
async fn cancelling_overflow_compaction_settles_its_card_before_the_agent_stops() {
    context_rejection(OverflowCase::Cancelled).await;
}

#[tokio::test]
async fn resumed_compaction_preserves_every_accepted_input_after_reopen() {
    resumed_compaction(false).await;
}

#[tokio::test]
async fn manual_compaction_after_reopen_summarizes_only_completed_turns() {
    resumed_compaction(true).await;
}

async fn resumed_compaction(manual: bool) {
    const EARLY: &str = "earlier completed work";
    const INPUTS: [&str; 3] = [
        "Keep the original goal.",
        "Keep the added constraint.",
        "Use the new clarification.",
    ];
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    config.config.handoff.enabled = true;
    let prior = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                last_user(&request_body(request)).is_some_and(|text| text.starts_with(EARLY))
            });
            then.status(200)
                .body(response(json!({"content": EARLIER_REPLY}), "stop"));
        })
        .await;
    let failed = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(|request| last_user(&request_body(request)) == Some(INPUTS[1]));
            then.status(400).body("initial provider failure");
        })
        .await;
    let session = Session::open(config.clone()).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    session
        .send(Input::new(
            "prior",
            "main",
            // Leave room for the real system prompt and the three active inputs.
            // The HTTP fixture must trigger overflow after reopen.
            format!("{EARLY} {}", "verified facts ".repeat(768)),
        ))
        .unwrap();
    idle(&session, "main").await;
    for (id, text) in ["first", "steer"].into_iter().zip(INPUTS) {
        let mut input = Input::new(id, "main", text);
        input.activation = Activation::Enqueue;
        session.send(input).unwrap();
    }
    session.advance("main").unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while session.agent("main").unwrap().status == AgentStatus::Running {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        AgentStatus::Interrupted,
        session.agent("main").unwrap().status
    );
    failed.assert_hits_async(1).await;
    failed.delete_async().await;
    prior.assert_hits_async(1).await;
    config.session_id = Some(session.id().into());
    session.close().await.unwrap();

    let overflow = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .body_contains(EARLY)
                .matches(|request| last_user(&request_body(request)) == Some(INPUTS[2]));
            then.status(400).json_body(
                json!({"error":{"code":"context_length_exceeded","message":"test overflow"}}),
            );
        })
        .await;
    let summary = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                last_user(&request_body(request))
                    .is_some_and(|text| text.starts_with("Write a checkpoint"))
                    && common::capture_http_request(request)
            });
            then.status(200)
                .body(response(json!({"content":CHECKPOINT}), "stop"));
        })
        .await;
    let replacement = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .body_contains("<kuku_checkpoint>")
                .matches(|request| {
                    last_user(&request_body(request)) == Some(INPUTS[2])
                        && common::capture_http_request(request)
                });
            then.status(200)
                .body(response(json!({"content":"Resumed."}), "stop"));
        })
        .await;
    let reopened = Session::open(config).await.unwrap();
    if manual {
        reopened.compact_command("compact", "main").unwrap();
        assert_eq!(
            AgentStatus::Interrupted,
            reopened.wait_for_agent("main").await.unwrap().status
        );
    }
    let mut input = Input::new("clarify", "main", INPUTS[2]);
    input.activation = Activation::Enqueue;
    reopened.send(input).unwrap();
    reopened.advance("main").unwrap();
    idle(&reopened, "main").await;
    overflow.assert_hits_async(usize::from(!manual)).await;
    summary.assert_hits_async(1).await;
    replacement.assert_hits_async(1).await;
    let bodies = common::take_http_requests(&path);
    let [summary, replacement] = bodies.as_slice() else {
        panic!("expected one checkpoint and one resumed request");
    };
    if manual {
        let source = summary.to_string();
        assert!(source.contains(EARLY) && source.contains(EARLIER_REPLY));
        assert!(INPUTS.iter().all(|input| !source.contains(*input)));
    }
    let user = replacement["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|msg| msg["role"] == "user")
        .filter_map(|msg| msg["content"].as_str())
        .filter(|text| INPUTS.contains(text))
        .collect::<Vec<_>>();
    assert_eq!(INPUTS, user.as_slice());
    reopened.close().await.unwrap();
}

#[tokio::test]
async fn overflow_keeps_the_exact_body_of_a_reused_skill() {
    skill_after_compaction(SkillCompaction::Overflow).await;
}

#[tokio::test]
async fn manual_compaction_preserves_loaded_skill_results_in_an_interrupted_turn() {
    skill_after_compaction(SkillCompaction::Manual).await;
}

#[tokio::test]
async fn manual_compaction_restores_a_reused_skill_from_a_completed_turn() {
    skill_after_compaction(SkillCompaction::EarlierLoad).await;
}

#[tokio::test]
async fn overflow_does_not_report_a_discarded_skill_as_loaded() {
    skill_after_compaction(SkillCompaction::Discovery).await;
}

enum SkillCompaction {
    Overflow,
    Discovery,
    Manual,
    EarlierLoad,
}

async fn skill_after_compaction(case: SkillCompaction) {
    const INPUT: &str = "Load demo and check its status.";
    const MARKER: &str = "UNIQUE_INSTRUCTION_MARKER";
    let earlier = matches!(case, SkillCompaction::EarlierLoad);
    let manual = matches!(case, SkillCompaction::Manual) || earlier;
    let discovery_only = matches!(case, SkillCompaction::Discovery);
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    config.config.handoff.enabled = true;
    config.config.discovery.extra_project_paths = vec![workspace.path().join(".fixture")];
    let skill = workspace.path().join(".fixture/skills/demo");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        format!("---\nname: demo\ndescription: Compaction fixture.\n---\n{MARKER}\n"),
    )
    .unwrap();
    let call = |id: &str, name: &str, args: Value| {
        json!({
            "id":id, "type":"function", "function":{"name":name,"arguments":args.to_string()}
        })
    };
    let load = |id: &str| {
        let mut calls = vec![call(id, "use_skill", json!({"skill_name":"demo"}))];
        if manual {
            calls.push(call(
                &format!("{id}-docs"),
                "use_skill",
                json!({"skill_name":"kuku-docs"}),
            ));
        }
        calls
    };
    let discovery = |id| {
        vec![
            call(id, "list_skills", json!({})),
            call("search", "search_skills", json!({"query":"demo"})),
        ]
    };
    let proposal = |calls| response(json!({"tool_calls":calls}), "tool_calls");
    let first = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                let body = request_body(request);
                last_user(&body).is_some_and(|text| text.starts_with(INPUT))
                    && !contains_tool_pair(&body, "first")
                    && !body.to_string().contains("<kuku_checkpoint>")
            });
            then.status(200).body(proposal(load("first")));
        })
        .await;
    let repeat = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                let body = request_body(request);
                last_user(&body) == Some(INPUT)
                    && contains_tool_pair(&body, "first")
                    && !contains_tool_pair(&body, "repeat")
            });
            let calls = if discovery_only {
                discovery("repeat")
            } else {
                load("repeat")
            };
            then.status(200).body(proposal(calls));
        })
        .await;
    let discovery = if manual {
        Some(
            server
                .mock_async(|when, then| {
                    when.method(POST).path(&path).matches(|request| {
                        let body = request_body(request);
                        contains_tool_pair(&body, "repeat")
                            && !contains_tool_pair(&body, "discover")
                    });
                    then.status(200).body(proposal(discovery("discover")));
                })
                .await,
        )
    } else {
        None
    };
    let failure = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                let body = request_body(request);
                contains_tool_pair(&body, "repeat")
                    && !body.to_string().contains("<kuku_checkpoint>")
                    && common::capture_http_request(request)
            });
            if manual {
                then.status(400).body("interrupted after discovery");
            } else {
                then.status(400).json_body(
                    json!({"error":{"code":"context_length_exceeded","message":"test overflow"}}),
                );
            }
        })
        .await;
    let reload = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .body_contains("Skill reuse expired")
                .matches(|request| {
                    !contains_tool_pair(&request_body(request), "reload-docs")
                        && common::capture_http_request(request)
                });
            then.status(200).body(proposal(vec![call(
                "reload-docs",
                "use_skill",
                json!({"skill_name":"kuku-docs"}),
            )]));
        })
        .await;
    let answer = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"content":"done"}), "stop"));
        })
        .await;
    let session = Session::open(config.clone()).await.unwrap();
    let mut selection = agent();
    selection.no_skills = false;
    selection.tools = Some(vec![
        "use_skill".into(),
        "list_skills".into(),
        "search_skills".into(),
    ]);
    session.create_agent("create", "main", selection).unwrap();
    let prior = format!(
        "{}{}",
        if earlier { INPUT } else { "" },
        "Earlier findings. ".repeat(800)
    );
    send_and_settle(&session, "prior", &prior).await;
    let session = if manual {
        session.send(Input::new("load", "main", INPUT)).unwrap();
        assert_eq!(
            session.wait_for_agent("main").await.unwrap().status,
            AgentStatus::Interrupted
        );
        config.session_id = Some(session.id().into());
        session.close().await.unwrap();
        drop(session);
        // Checkpointing must use the admitted snapshot even when the
        // original package is unavailable until the task resumes.
        let path = skill.join("SKILL.md");
        let contents = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let reopened = Session::open(config).await.unwrap();
        reopened.compact_command("compact", "main").unwrap();
        assert_eq!(
            reopened.wait_for_agent("main").await.unwrap().status,
            AgentStatus::Interrupted
        );
        std::fs::write(path, contents).unwrap();
        reopened.advance("main").unwrap();
        idle(&reopened, "main").await;
        reopened
    } else {
        send_and_settle(&session, "load", INPUT).await;
        session
    };
    session.close().await.unwrap();
    for step in [first, repeat, failure].into_iter().chain(discovery) {
        step.assert_hits_async(1).await;
    }
    reload.assert_hits_async(usize::from(earlier)).await;
    answer.assert_hits_async(3).await;
    let requests = common::take_http_requests(&path);
    let [_, rejected, _, resumed, followup @ ..] = requests.as_slice() else {
        panic!("expected prior task, failed request, checkpoint and replacement");
    };
    fn result<'a>(body: &'a Value, id: &str) -> &'a str {
        body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["tool_call_id"] == id)
            .unwrap()["content"]
            .as_str()
            .unwrap()
    }
    let original = result(rejected, "first");
    assert!(original.contains(MARKER));
    assert!(resumed.to_string().contains("<kuku_checkpoint>"));
    assert_eq!(contains_tool_pair(resumed, "first"), manual && !earlier);
    assert!(contains_tool_pair(resumed, "repeat"));
    if manual || discovery_only {
        let loaded = |body: &Value, id: &str, name: &str| {
            let page: Value = serde_json::from_str(result(body, id)).unwrap();
            page["skills"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["name"] == name)
                .unwrap()["loaded"]
                .as_bool()
                .unwrap()
        };
        for id in [if manual { "discover" } else { "repeat" }, "search"] {
            assert!(loaded(rejected, id, "demo"));
            assert_eq!(loaded(resumed, id, "demo"), manual);
        }
        if manual {
            assert!(loaded(rejected, "discover", "kuku-docs"));
            assert_eq!(loaded(resumed, "discover", "kuku-docs"), !earlier);
        }
    }
    if discovery_only {
        assert!(!resumed.to_string().contains(MARKER));
        return;
    }
    assert!(result(rejected, "repeat").contains("is already in your context at this revision."));
    assert_eq!(result(rejected, "repeat"), result(resumed, "repeat"));
    assert_eq!(resumed.to_string().matches(MARKER).count(), 1);
    assert!(
        resumed["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["content"] == original)
    );
    if manual {
        assert!(result(rejected, "repeat-docs").contains("is already in your context"));
        let docs = if earlier {
            assert!(
                !resumed
                    .to_string()
                    .contains("<!-- skill-revision: builtin ")
            );
            assert!(result(resumed, "repeat-docs").contains("Call use_skill again"));
            result(&followup[0], "reload-docs")
        } else {
            assert_eq!(
                result(rejected, "repeat-docs"),
                result(resumed, "repeat-docs")
            );
            result(resumed, "first-docs")
        };
        assert_eq!(docs, result(rejected, "first-docs"));
        let dir = docs
            .lines()
            .next()
            .unwrap()
            .strip_prefix("<!-- loaded: ")
            .unwrap()
            .strip_suffix(" -->")
            .unwrap();
        assert!(
            std::path::Path::new(dir)
                .join("references/docs/en/index.md")
                .is_file(),
            "{dir}"
        );
    }
}

#[tokio::test]
async fn a_selected_skill_survives_compaction_before_dispatch() {
    selected_skill_survives_compaction(false).await;
}

#[tokio::test]
async fn a_selected_skill_survives_compaction_after_a_tool_result() {
    selected_skill_survives_compaction(true).await;
}

async fn selected_skill_survives_compaction(after_dispatch: bool) {
    const OLD: &str = "OLDER-INPUT-WITH-ORIGINAL-SKILL";
    const INPUT: &str = "Select the same skill again in this turn.";
    const SKILL: &str = "Unique selected skill instructions from disk.";
    const CATALOG_CHANGE: &str = "Added: new-after-checkpoint";
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    config.config.handoff.enabled = true;
    config.config.handoff.threshold = 0.98;
    config.limits.max_request_bytes = Some(if after_dispatch { 96 } else { 48 } * 1024);
    config
        .config
        .models
        .get_mut(&config.config.default_model)
        .unwrap()
        .context_window = Some(131_072);
    config.config.discovery.extra_project_paths = vec![workspace.path().join(".fixture")];
    let skill = workspace.path().join(".fixture/skills/keep-selected");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        format!(
            "---\nname: keep-selected\ndescription: Compaction fixture.\n---\n{SKILL}\n{}",
            if after_dispatch {
                "Selected instruction details. ".repeat(480)
            } else {
                String::new()
            }
        ),
    )
    .unwrap();

    let tool = if after_dispatch {
        let first_step = server
            .mock_async(|when, then| {
                when.method(POST).path(&path).matches(|request| {
                    let body = request_body(request);
                    let wire = body.to_string();
                    wire.contains(OLD)
                        && wire.contains(INPUT)
                        && wire.matches(SKILL).count() == 1
                        && !contains_tool_pair(&body, "selected-list")
                        && !last_user(&body)
                            .is_some_and(|text| text.starts_with("Write a checkpoint"))
                });
                then.status(200).body(response(
                    json!({"tool_calls":[{"id":"selected-list","type":"function",
                "function":{"name":"list_skills","arguments":"{}"}}]}),
                    "tool_calls",
                ));
            })
            .await;
        let overflow = server
            .mock_async(|when, then| {
                when.method(POST).path(&path).matches(|request| {
                    let body = request_body(request);
                    let wire = body.to_string();
                    wire.contains(OLD)
                        && wire.contains(INPUT)
                        && wire.matches(SKILL).count() == 1
                        && contains_tool_pair(&body, "selected-list")
                        && !last_user(&body)
                            .is_some_and(|text| text.starts_with("Write a checkpoint"))
                });
                then.status(400).json_body(
                    json!({"error":{"code":"context_length_exceeded","message":"test overflow"}}),
                );
            })
            .await;
        Some((first_step, overflow))
    } else {
        None
    };
    let session = Session::open(config.clone()).await.unwrap();
    let mut configured = agent();
    configured.no_skills = false;
    configured.tools = Some(vec!["list_skills".into()]);
    session
        .create_agent("create", "main", configured.clone())
        .unwrap();

    let prior = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                let body = request_body(request);
                let wire = body.to_string();
                wire.contains(OLD)
                    && wire.contains(SKILL)
                    && !wire.contains(INPUT)
                    && !last_user(&body).is_some_and(|text| text.starts_with("Write a checkpoint"))
            });
            then.status(200)
                .body(response(json!({"content":EARLIER_REPLY}), "stop"));
        })
        .await;
    let mut first = Input::new(
        "first",
        "main",
        format!("{OLD}\n{}", "old details ".repeat(2100)),
    );
    first.bootstrap_skill = Some("keep-selected".into());
    session.send(first).unwrap();
    idle(&session, "main").await;
    prior.assert_hits_async(1).await;

    let added = workspace
        .path()
        .join(".fixture/skills/new-after-checkpoint");
    std::fs::create_dir_all(&added).unwrap();
    std::fs::write(
        added.join("SKILL.md"),
        "---\nname: new-after-checkpoint\ndescription: Fresh catalog entry.\n---\nSkill body stays on demand.\n",
    )
    .unwrap();

    let checkpoint = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                last_user(&request_body(request))
                    .is_some_and(|text| text.starts_with("Write a checkpoint"))
            });
            then.status(200)
                .body(response(json!({"content":CHECKPOINT}), "stop"));
        })
        .await;
    let replacement = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                let body = request_body(request);
                let wire = body.to_string();
                !wire.contains(OLD)
                    && wire.contains(INPUT)
                    && wire.matches(SKILL).count() == 1
                    && wire.matches(CATALOG_CHANGE).count() == 1
                    && common::capture_http_request(request)
            });
            then.status(200).body(response(
                json!({"content":"Kept the selected skill."}),
                "stop",
            ));
        })
        .await;

    let mut next = Input::new(
        "second",
        "main",
        format!("{INPUT}\n{}", "new details ".repeat(2100)),
    );
    next.bootstrap_skill = Some("keep-selected".into());
    session.send(next).unwrap();
    idle(&session, "main").await;
    if let Some((first_step, overflow)) = tool {
        first_step.assert_hits_async(1).await;
        overflow.assert_hits_async(1).await;
    }
    checkpoint.assert_hits_async(1).await;
    replacement.assert_hits_async(1).await;
    let replacements = common::take_http_requests(&path);
    let [replacement] = replacements.as_slice() else {
        panic!("expected the selected Skill in one replacement request");
    };
    assert_eq!(
        after_dispatch,
        contains_tool_pair(replacement, "selected-list")
    );
    assert_eq!(
        Some("Kept the selected skill."),
        session.agent("main").unwrap().last_output.as_deref()
    );
    config.session_id = Some(session.id().into());
    session.close().await.unwrap();

    let disabled = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                let wire = request_body(request).to_string();
                wire.contains("Without the Skill catalog.")
                    && wire.contains(INPUT)
                    && !wire.contains("<kuku_skill_catalog>")
                    && !wire.contains("<kuku_skill_changes>")
            });
            then.status(200)
                .body(response(json!({"content":"Catalog disabled."}), "stop"));
        })
        .await;
    let reopened = Session::open(config).await.unwrap();
    configured.no_skills = true;
    configured.tools = Some(Vec::new());
    reopened
        .configure_agent("disable", "main", configured)
        .unwrap();
    reopened
        .send(Input::new(
            "no-catalog",
            "main",
            "Without the Skill catalog.",
        ))
        .unwrap();
    idle(&reopened, "main").await;
    disabled.assert_hits_async(1).await;
    reopened.close().await.unwrap();
}

fn contains_tool_pair(body: &Value, id: &str) -> bool {
    body["messages"].as_array().unwrap().windows(2).any(|pair| {
        pair[0]["tool_calls"][0]["id"] == id
            && pair[1]["role"] == "tool"
            && pair[1]["tool_call_id"] == id
    })
}

#[derive(Clone, Copy)]
enum OverflowCase {
    Continue,
    RejectedAgain,
    NoBudget,
    Cancelled,
}

async fn context_rejection(case: OverflowCase) {
    const PRIOR: &str = "OLD-UNCOMPRESSED-DETAIL";
    const CURRENT: &str = "Continue the current task.";
    const DONE: &str = "The current task resumed successfully.";
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    config.config.handoff.enabled = true;
    config.config.handoff.threshold = 0.98;
    config.limits.max_request_bytes = Some(64 * 1024);
    if matches!(case, OverflowCase::NoBudget) {
        config.limits.max_requests_per_open = Some(4);
    }
    let session = Session::open(config.clone()).await.unwrap();
    let mut agent = agent();
    agent.tools = Some(vec!["write_file".into()]);
    session.create_agent("create", "main", agent).unwrap();
    let initial = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|req| {
                last_user(&request_body(req)).is_some_and(|text| text.starts_with(PRIOR))
            });
            then.status(200)
                .body(response(json!({"content": EARLIER_REPLY}), "stop"));
        })
        .await;
    let first_step = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .body_contains(PRIOR)
                .matches(|req| {
                    let body = request_body(req);
                    last_user(&body) == Some(CURRENT)
                        && !contains_tool_pair(&body, "overflow-write")
                });
            let arguments =
                json!({"path":"result.txt","content":"written once","brief":"Write result"});
            then.status(200).body(response(
                json!({"tool_calls":[{"id":"overflow-write","type":"function",
                    "function":{"name":"write_file","arguments":arguments.to_string()}}
                ]}),
                "tool_calls",
            ));
        })
        .await;
    let context_error = json!({"error":{"code":"context_length_exceeded","message":"The deployed context window is smaller."}});
    let rejected = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .body_contains(PRIOR)
                .matches(|req| {
                    let body = request_body(req);
                    last_user(&body) == Some(CURRENT)
                        && contains_tool_pair(&body, "overflow-write")
                        && req.body.as_deref().unwrap().len() < 48 * 1024
                });
            then.status(400).json_body(context_error.clone());
        })
        .await;
    let summary = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|req| {
                last_user(&request_body(req))
                    .is_some_and(|text| text.starts_with("Write a checkpoint"))
            });
            let delay = if matches!(case, OverflowCase::Cancelled) {
                Duration::from_secs(2)
            } else {
                Duration::ZERO
            };
            then.status(200)
                .delay(delay)
                .body(response(json!({"content": CHECKPOINT}), "stop"));
        })
        .await;
    let resumed = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .body_contains("<kuku_checkpoint>")
                .matches(|req| {
                    let body = request_body(req);
                    last_user(&body) == Some(CURRENT)
                        && contains_tool_pair(&body, "overflow-write")
                        && !body.to_string().contains(PRIOR)
                        && body.to_string().contains("result.txt")
                });
            if matches!(case, OverflowCase::RejectedAgain) {
                then.status(400).json_body(context_error.clone());
            } else {
                then.status(200)
                    .body(response(json!({"content": DONE}), "stop"));
            }
        })
        .await;
    session
        .send(Input::new(
            "earlier",
            "main",
            format!("{PRIOR} {}", "earlier investigation ".repeat(400)),
        ))
        .unwrap();
    idle(&session, "main").await;
    session
        .send(Input::new("continue", "main", CURRENT))
        .unwrap();
    if matches!(case, OverflowCase::Cancelled) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while summary.hits_async().await == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        session.cancel("main").await.unwrap();
    }
    let agent = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snapshot = session.agent("main").unwrap();
            if snapshot.status != AgentStatus::Running {
                break snapshot;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let (expected_status, summaries, expected_replacement, missing_usage) = match case {
        OverflowCase::Continue => {
            assert_eq!(Some(DONE), agent.last_output.as_deref());
            (AgentStatus::Idle, 1, 1, 1)
        }
        OverflowCase::RejectedAgain | OverflowCase::NoBudget => {
            assert!(
                agent
                    .last_error
                    .as_deref()
                    .unwrap()
                    .contains("context_length_exceeded")
            );
            let replacements = usize::from(matches!(case, OverflowCase::RejectedAgain));
            (
                AgentStatus::Interrupted,
                replacements,
                replacements,
                1 + replacements as u64,
            )
        }
        OverflowCase::Cancelled => (AgentStatus::Stopped, 1, 0, 2),
    };
    assert_eq!(expected_status, agent.status, "{:?}", agent.last_error);
    assert_eq!(
        (3 + summaries + expected_replacement) as u64,
        agent.usage.model_requests
    );
    assert_eq!(missing_usage, agent.usage.unreported_requests);
    assert_eq!(
        "written once",
        std::fs::read_to_string(workspace.path().join("result.txt")).unwrap()
    );
    let events = EventStore::replay(session.events_path()).unwrap();
    let current = events
        .iter()
        .filter(|event| {
            matches!(&event.payload,
        EventPayload::MessageUser { text, .. } if text == CURRENT)
        })
        .count();
    let writes = events
        .iter()
        .filter(|event| {
            matches!(&event.payload,
        EventPayload::ToolCall { tool_call_id, .. } if tool_call_id == "overflow-write")
        })
        .count();
    assert_eq!((1, 1), (current, writes));
    let steps = facts(&events, "runtime.step_prepared", "main");
    assert_eq!(3 + expected_replacement, steps.len());
    let rejection = facts(&events, "runtime.model_rejected", "main");
    assert_eq!(1, rejection.len());
    assert_eq!(steps[2]["request_id"], rejection[0]["request_id"]);
    let compactions = facts(&events, "runtime.compaction_started", "main");
    assert_eq!(summaries, compactions.len());
    if matches!(case, OverflowCase::Cancelled) {
        let finished = facts(&events, "runtime.compaction_finished", "main");
        assert_eq!(1, finished.len());
        assert_eq!("cancelled", finished[0]["status"]);
        assert!(finished[0]["elapsed_ms"].as_u64().is_some());
    }
    if expected_replacement != 0 {
        assert_eq!(steps[2]["turn"], steps[3]["turn"]);
        assert_ne!(steps[2]["request_id"], steps[3]["request_id"]);
        assert_ne!(steps[2]["segment"], steps[3]["segment"]);
        assert!(
            steps[3]["request_bytes"].as_u64().unwrap()
                < steps[2]["request_bytes"].as_u64().unwrap()
        );
        assert_eq!(
            rejection[0]["request_id"],
            compactions[0]["rejected_request_id"]
        );
        let finished = &facts(&events, "runtime.compaction_finished", "main")[0];
        assert_eq!("completed", finished["status"]);
        assert!(
            finished["summary"]
                .as_str()
                .unwrap()
                .ends_with("## Confirmed changed files\n\n- \"result.txt\"")
        );
        let files = facts(&events, "runtime.checkpoint_file_changes", "main");
        assert_eq!(1, files.len());
        assert_eq!(finished["segment"], files[0]["segment"]);
        assert_eq!("result.txt", files[0]["files"][0][0]);
        assert_eq!(1, files[0]["files"][0][1]["writes"]);
    }
    initial.assert_hits_async(1).await;
    first_step.assert_hits_async(1).await;
    rejected.assert_hits_async(1).await;
    summary.assert_hits_async(summaries).await;
    resumed.assert_hits_async(expected_replacement).await;
    config.session_id = Some(session.id().into());
    session.close().await.unwrap();
    if matches!(case, OverflowCase::Continue) {
        // The next checkpoint consumes the native tool pair. Its file change
        // already belongs to the first checkpoint, even after a journal reopen.
        let reopened = Session::open(config).await.unwrap();
        reopened.compact_command("after-write", "main").unwrap();
        idle(&reopened, "main").await;
        let events = EventStore::replay(reopened.events_path()).unwrap();
        let finished = facts(&events, "runtime.compaction_finished", "main");
        assert_eq!(2, finished.len());
        assert_eq!("completed", finished[1]["status"]);
        assert_eq!(finished[0]["summary"], finished[1]["summary"]);
        assert_eq!(
            1,
            facts(&events, "runtime.checkpoint_file_changes", "main").len()
        );
        reopened.close().await.unwrap();
    }
}

#[tokio::test]
async fn manual_compaction_auth_failure_preserves_the_last_request() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    let key = data.path().join("fixture-key");
    common::write_fixture_key(&key);
    config.config.providers.get_mut("openai").unwrap().api_key =
        kuku::config::ApiKey::File(key.clone());
    config.limits.max_requests_per_open = Some(3);
    let model = server
        .mock_async(|when, then| {
            when.method(POST).path(&path);
            then.status(200)
                .body(response(json!({"content": EARLIER_REPLY}), "stop"));
        })
        .await;
    let session = Session::open(config).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    session
        .send(Input::new("first", "main", "MAIN_OLD. ".repeat(420)))
        .unwrap();
    idle(&session, "main").await;
    session
        .send(Input::new("second", "main", "MAIN_RECENT"))
        .unwrap();
    idle(&session, "main").await;
    model.assert_hits_async(2).await;
    model.delete_async().await;
    let before = session.agent("main").unwrap().usage;
    assert_eq!(2, before.model_requests);
    let summary = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .body_contains("Write a checkpoint for the same agent");
            then.status(200)
                .body(response(json!({"content": CHECKPOINT}), "stop"));
        })
        .await;

    std::fs::remove_file(&key).unwrap();
    let failed = session.compact_command("missing-key", "main").unwrap();
    idle(&session, "main").await;
    let after = session.agent("main").unwrap();
    assert!(after.last_error.unwrap().contains("credentials"));
    assert_eq!(before, after.usage);
    summary.assert_hits_async(0).await;
    let events = session.events(failed.event_id, 128).unwrap();
    for kind in [
        "runtime.compaction_started",
        "runtime.compaction_finished",
        "runtime.model_dispatched",
        "runtime.model_usage",
    ] {
        assert!(facts(&events, kind, "main").is_empty(), "{kind}");
    }

    common::write_fixture_key(&key);
    let retry = session.compact_command("restored-key", "main").unwrap();
    idle(&session, "main").await;
    let done = session.agent("main").unwrap();
    assert_eq!(None, done.last_error);
    assert_eq!(3, done.usage.model_requests);
    summary.assert_hits_async(1).await;
    let events = session.events(retry.event_id, 128).unwrap();
    let finished = facts(&events, "runtime.compaction_finished", "main");
    assert_eq!(1, finished.len());
    assert_eq!("completed", finished[0]["status"]);
    session.close().await.unwrap();
}

#[tokio::test]
async fn manual_compaction_only_summarizes_the_selected_agents_completed_work() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (original, path) = options(&server, workspace.path(), data.path());
    let model = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                common::capture_http_request(request)
                    && !request
                        .body
                        .as_ref()
                        .unwrap()
                        .windows(b"Write a checkpoint".len())
                        .any(|window| window == b"Write a checkpoint")
            });
            then.status(200)
                .body(response(json!({"content":"answer"}), "stop"));
        })
        .await;
    let session = Session::open(original).await.unwrap();
    session
        .create_agent("create-main", "main", agent())
        .unwrap();
    session
        .create_agent("create-reviewer", "reviewer", agent())
        .unwrap();
    let large_request = "MAIN_OLD. ".repeat(420);
    for (command, target, text) in [
        ("main-first", "main", large_request.as_str()),
        ("review-first", "reviewer", "REVIEW_OLD"),
        ("main-second", "main", "MAIN_RECENT"),
    ] {
        session.send(Input::new(command, target, text)).unwrap();
        idle(&session, target).await;
    }

    let previous = session.agent("main").unwrap();
    let rejected = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .body_contains("Write a checkpoint for the same agent");
            then.status(502);
        })
        .await;
    let first_attempt = session.compact_command("compress", "main").unwrap();
    assert_eq!(
        first_attempt.event_id,
        session
            .compact_command("compress", "main")
            .unwrap()
            .event_id
    );
    idle(&session, "main").await;
    assert!(
        session
            .restore_context_command("undo-failed", "main")
            .is_err()
    );
    rejected.assert_hits_async(1).await;
    rejected.delete_async().await;
    let summary = server.mock_async(|when, then| {
        when.method(POST).path(&path).body_contains("Write a checkpoint for the same agent")
            .body_contains("MAIN_OLD")
            .body_contains("MAIN_RECENT")
            .matches(|request| !request_body(request).to_string().contains("REVIEW_OLD"));
        then.status(200).delay(Duration::from_millis(150)).body(response(
            json!({"content":"## Delivered and verified\nMAIN_SUMMARY, prior answer delivered.\n## Course corrections\nRecheck src/parser.rs at parse_range before editing."}),
            "stop",
        ));
    }).await;
    session.compact_command("retry", "main").unwrap();
    assert_eq!(AgentStatus::Running, session.agent("main").unwrap().status);
    idle(&session, "main").await;
    let current = session.agent("main").unwrap();
    assert_eq!(previous.turn, current.turn);
    assert_eq!(previous.last_output, current.last_output);
    assert_eq!(
        previous.usage.model_requests + 2,
        current.usage.model_requests
    );
    assert_eq!(None, current.last_error);

    session
        .send(Input::new("review-next", "reviewer", "REVIEW_NEXT"))
        .unwrap();
    idle(&session, "reviewer").await;
    session
        .send(Input::new("main-next", "main", "MAIN_NEXT"))
        .unwrap();
    idle(&session, "main").await;
    let undo = session
        .restore_context_command("undo-compaction", "main")
        .unwrap();
    assert_eq!(
        undo.event_id,
        session
            .restore_context_command("undo-compaction", "main")
            .unwrap()
            .event_id
    );
    session
        .send(Input::new("main-after-undo", "main", "MAIN_RESTORED"))
        .unwrap();
    idle(&session, "main").await;
    let events = EventStore::replay(session.events_path()).unwrap();
    session.close().await.unwrap();

    model.assert_hits_async(6).await;
    summary.assert_hits_async(1).await;
    let bodies = common::take_http_requests(&path)
        .into_iter()
        .filter(|body| !body.to_string().contains("Write a checkpoint"))
        .collect::<Vec<_>>();
    assert_eq!(6, bodies.len());
    assert!(
        bodies[3]["messages"]
            .as_array()
            .unwrap()
            .starts_with(bodies[1]["messages"].as_array().unwrap())
    );
    assert!(!bodies[3].to_string().contains("MAIN_SUMMARY"));
    let main_body = bodies[4].to_string();
    assert!(!main_body.contains("MAIN_OLD"));
    assert!(main_body.contains("MAIN_SUMMARY") && !main_body.contains("MAIN_RECENT"));
    assert!(!main_body.contains("REVIEW_OLD"));
    assert!(main_body.contains("src/parser.rs at parse_range"));
    assert_eq!(1, main_body.matches("<kuku_runtime_date>").count());
    let restored = bodies[5].to_string();
    assert!(restored.contains("MAIN_OLD") && restored.contains("MAIN_NEXT"));
    assert!(restored.contains("MAIN_RECENT") && !restored.contains("REVIEW_OLD"));
    assert!(!restored.contains("MAIN_SUMMARY"));
    let compactions = facts(&events, "runtime.compaction_finished", "main");
    assert_eq!(compactions[0]["status"], "failed");
    assert!(
        compactions[0]["reason"]
            .as_str()
            .unwrap()
            .contains("Provider error")
    );
    assert_eq!(compactions[1]["status"], "completed");
    assert_eq!(
        1,
        facts(&events, "runtime.context_segment", "reviewer").len()
    );
    let segments = facts(&events, "runtime.context_segment", "main");
    assert_eq!(2, segments.len());
    assert_eq!("compaction", segments[1]["reason"]);
    assert_eq!(segments[0]["id"], segments[1]["predecessor"]);
    assert_eq!(
        6,
        events
            .iter()
            .filter(|event| matches!(&event.payload, EventPayload::MessageUser { .. }))
            .count()
    );
    assert_eq!(
        6,
        events
            .iter()
            .filter(|event| matches!(&event.payload, EventPayload::TurnStarted { .. }))
            .count()
    );
}

#[tokio::test]
async fn undo_after_reopen_restores_only_the_preceding_checkpoint() {
    const KEEP: &str = "KEEP_ORIGINAL_USER";
    const BEFORE_REOPEN: &str = "CHECKPOINT_B_BEFORE_REOPEN";
    const AFTER_REOPEN: &str = "CHECKPOINT_B_AFTER_REOPEN";
    const AFTER_UNDO: &str = "CHECKPOINT_A_AFTER_UNDO";
    const REWOUND: &str = "REWOUND_BEFORE_BOTH";
    const FIRST: &str = "## Delivered and verified\nCHECKPOINT_A_SUMMARY. Phase A was delivered.";
    const SECOND: &str =
        "## Delivered and verified\nCHECKPOINT_B_SUMMARY. Phases A and B were delivered.";

    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    config.limits.max_request_bytes = Some(WIRE_LIMIT);
    let normal = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                let body = request_body(request);
                let last = last_user(&body).unwrap_or_default();
                let effect = last.starts_with("A_OLD") || last.starts_with("B_OLD");
                !last.starts_with("Write a checkpoint for the same agent")
                    && (!effect
                        || body["messages"].as_array().unwrap().last().unwrap()["role"] == "tool")
                    && common::capture_http_request(request)
            });
            then.status(200).body(response(
                json!({"content":"Verified and delivered."}),
                "stop",
            ));
        })
        .await;
    let mut writes = Vec::new();
    for (prompt, call, file) in [("A_OLD", "a-write", "a.txt"), ("B_OLD", "b-write", "b.txt")] {
        let matcher: fn(&HttpMockRequest) -> bool = if prompt == "A_OLD" {
            |request| first_request_for_effect(request, "A_OLD")
        } else {
            |request| first_request_for_effect(request, "B_OLD")
        };
        let (tool, args) = if prompt == "A_OLD" {
            ("write_file", json!({"path":file,"content":prompt}))
        } else {
            (
                "run_js",
                json!({"code":r#"
                await tools.write_file({path:"b.txt", content:"B_OLD\nold line\n"});
                await tools.read_file({path:"b.txt"});
                return (await tools.edit_file({path:"b.txt", old_text:"old line", new_text:"new line"})).replacement_count;
            "#}),
            )
        };
        let result = json!({"tool_calls":[{"id":call,"type":"function","function":{
            "name":tool,"arguments":args.to_string()
        }}]});
        writes.push(
            server
                .mock_async(|when, then| {
                    when.method(POST).path(&path).matches(matcher);
                    then.status(200).body(response(result, "tool_calls"));
                })
                .await,
        );
    }
    let mut summaries = Vec::new();
    for (has_predecessor, checkpoint) in [(false, FIRST), (true, SECOND)] {
        let matcher: fn(&HttpMockRequest) -> bool = if has_predecessor {
            |request| checkpoint_request_with_predecessor(request, true)
        } else {
            |request| checkpoint_request_with_predecessor(request, false)
        };
        summaries.push(
            server
                .mock_async(|when, then| {
                    when.method(POST).path(&path).matches(matcher);
                    then.status(200)
                        .body(response(json!({"content":checkpoint}), "stop"));
                })
                .await,
        );
    }

    let session = Session::open(config.clone()).await.unwrap();
    let mut selected = agent();
    selected.tools = Some(
        ["write_file", "edit_file", "read_file", "run_js"]
            .into_iter()
            .map(str::to_owned)
            .collect(),
    );
    session.create_agent("create", "main", selected).unwrap();
    send_and_settle(&session, KEEP, KEEP).await;
    let mut target = String::new();
    for (phase, turns) in [
        ("a", ["A_OLD", "A_RECENT", "A_TAIL"]),
        ("b", ["B_OLD", "B_RECENT", "B_TAIL"]),
    ] {
        for turn in turns {
            let text = format!("{turn} {}", "evidence ".repeat(700));
            send_and_settle(&session, turn, &text).await;
            if turn == "A_OLD" {
                target = text;
            }
        }
        let before = session.agent("main").unwrap();
        session
            .compact_command(&format!("compact-{phase}"), "main")
            .unwrap();
        idle(&session, "main").await;
        let after = session.agent("main").unwrap();
        assert_eq!(None, after.last_error);
        assert_eq!(before.turn, after.turn);
        assert_eq!(before.last_output, after.last_output);
    }
    send_and_settle(&session, BEFORE_REOPEN, BEFORE_REOPEN).await;
    let journal = session.events_path().to_path_buf();
    config.session_id = Some(session.id().into());
    session.close().await.unwrap();

    let reopened = Session::open(config).await.unwrap();
    send_and_settle(&reopened, AFTER_REOPEN, AFTER_REOPEN).await;
    let undo = reopened
        .restore_context_command("undo-latest", "main")
        .unwrap();
    assert_eq!(
        undo.event_id,
        reopened
            .restore_context_command("undo-latest", "main")
            .unwrap()
            .event_id
    );
    send_and_settle(&reopened, AFTER_UNDO, AFTER_UNDO).await;
    let target_id = EventStore::replay(&journal).unwrap().into_iter().find(|event| {
        matches!(&event.payload, EventPayload::MessageUser { text, .. } if text == &target)
    }).unwrap().id;
    reopened
        .rewind_message("rewind-both", "main", target_id, &target, false)
        .unwrap();
    assert!(
        reopened
            .restore_context_command("undo-after-rewind", "main")
            .is_err()
    );
    send_and_settle(&reopened, REWOUND, REWOUND).await;
    reopened.close().await.unwrap();

    let events = EventStore::replay(&journal).unwrap();
    let compactions = facts(&events, "runtime.compaction_finished", "main");
    assert_eq!(2, compactions.len());
    for (index, (entry, expected)) in compactions.iter().zip([FIRST, SECOND]).enumerate() {
        assert_eq!("completed", entry["status"]);
        let summary = entry["summary"].as_str().unwrap();
        assert!(summary.starts_with(expected), "{summary}");
        let paths = summary
            .split_once("## Confirmed changed files\n\n")
            .unwrap()
            .1;
        let expected_paths = if index == 0 {
            "- \"a.txt\""
        } else {
            "- \"a.txt\"\n- \"b.txt\""
        };
        assert_eq!(expected_paths, paths);
        assert!(entry["after_bytes"].as_u64().unwrap() < entry["before_bytes"].as_u64().unwrap());
        assert!(entry["after_bytes"].as_u64().unwrap() < WIRE_LIMIT as u64);
    }
    for mock in [writes, summaries].into_iter().flatten() {
        mock.assert_hits_async(1).await;
    }
    normal.assert_hits_async(11).await;
    let bodies: Vec<_> = common::take_http_requests(&path)
        .into_iter()
        .filter(|body| {
            !last_user(body)
                .unwrap_or_default()
                .starts_with("Write a checkpoint for the same agent")
        })
        .collect();
    let steps = facts(&events, "runtime.step_prepared", "main");
    assert_eq!(13, bodies.len());
    assert_eq!(bodies.len(), steps.len());
    assert!(
        steps
            .iter()
            .all(|step| step["request_bytes"].as_u64().unwrap() <= WIRE_LIMIT as u64)
    );
    let request = |text: &str| {
        let index = bodies
            .iter()
            .position(|body| last_user(body).is_some_and(|last| last.starts_with(text)))
            .unwrap();
        (&bodies[index], &steps[index]["segment"])
    };
    let message_prefix = |earlier: &Value, later: &Value| {
        assert!(
            later["messages"]
                .as_array()
                .unwrap()
                .starts_with(earlier["messages"].as_array().unwrap())
        );
    };
    let (before_reopen, active_b) = request(BEFORE_REOPEN);
    let (after_reopen, reopened_b) = request(AFTER_REOPEN);
    let (after_undo, restored_a) = request(AFTER_UNDO);
    let (rewound, restored_original) = request(REWOUND);
    assert_eq!(&compactions[1]["segment"], active_b);
    assert_eq!(active_b, reopened_b);
    message_prefix(before_reopen, after_reopen);
    let reopened_text = after_reopen.to_string();
    assert_eq!(1, reopened_text.matches("CHECKPOINT_B_SUMMARY").count());
    assert!(!reopened_text.contains("CHECKPOINT_A_SUMMARY"));
    assert_eq!(&compactions[0]["segment"], restored_a);
    message_prefix(request("B_TAIL").0, after_undo);
    let messages = after_undo["messages"].as_array().unwrap();
    let last_reopened_turn = messages
        .iter()
        .position(|entry| entry["role"] == "user" && entry["content"] == AFTER_REOPEN)
        .unwrap();
    assert_eq!("assistant", messages[last_reopened_turn + 1]["role"]);
    assert_eq!(
        "Verified and delivered.",
        messages[last_reopened_turn + 1]["content"]
    );
    let after_undo = after_undo.to_string();
    assert_eq!(1, after_undo.matches("CHECKPOINT_A_SUMMARY").count());
    assert!(!after_undo.contains("CHECKPOINT_B_SUMMARY"));
    assert_eq!(request(KEEP).1, restored_original);
    message_prefix(request(KEEP).0, rewound);
    let rewound = rewound.to_string();
    assert!(rewound.contains("Verified and delivered."));
    assert!(
        !rewound.contains("<kuku_checkpoint>")
            && !rewound.contains("A_OLD")
            && !rewound.contains("B_OLD")
    );
    for (id, path, text) in [
        ("a-write", "a.txt", "A_OLD"),
        ("b-write", "b.txt", "B_OLD\nnew line\n"),
    ] {
        assert_eq!(1, events.iter().filter(|event| {
            matches!(&event.payload, EventPayload::ToolResult { tool_call_id, status, .. } if tool_call_id == id && status == "ok")
        }).count());
        assert_eq!(
            text,
            std::fs::read_to_string(workspace.path().join(path)).unwrap()
        );
    }
}

fn first_request_for_effect(request: &HttpMockRequest, prompt: &str) -> bool {
    let body = request_body(request);
    last_user(&body).is_some_and(|text| text.starts_with(prompt))
        && body["messages"].as_array().unwrap().last().unwrap()["role"] == "user"
        && common::capture_http_request(request)
}

fn checkpoint_request_with_predecessor(request: &HttpMockRequest, expected: bool) -> bool {
    let body = request_body(request);
    last_user(&body).is_some_and(|text| text.starts_with("Write a checkpoint for the same agent"))
        && body.to_string().contains("CHECKPOINT_A_SUMMARY") == expected
        && common::capture_http_request(request)
}

async fn send_and_settle(session: &Session, command: &str, text: &str) {
    session.send(Input::new(command, "main", text)).unwrap();
    idle(session, "main").await;
}

#[tokio::test]
async fn reopening_records_a_terminal_outcome_for_an_abandoned_compaction() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    let ordinary = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .body_contains("Already answered");
            then.status(200)
                .body(response(json!({"content":"Delivered reply"}), "stop"));
        })
        .await;
    let session = Session::open(config.clone()).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    session
        .send(Input::new("complete", "main", "Already answered"))
        .unwrap();
    idle(&session, "main").await;
    let before = session.agent("main").unwrap();
    let journal = session.events_path().to_path_buf();
    config.session_id = Some(session.id().into());
    session.close().await.unwrap();

    let mut journal_writer = EventStore::open(&journal).unwrap();
    let request = journal_writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.operation", "record":{
                "operation":"compaction_requested", "address":"main", "turn":before.turn,
                "command":{"command_id":"abandoned","fingerprint":"fixture"},
            },
        })))
        .unwrap();
    let request_id = format!("compact_{}", request.id);
    journal_writer
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.compaction_started", "agent":"main", "turn":before.turn,
            "request_id":request_id,
        })))
        .unwrap();
    drop(journal_writer);

    let reopened = Session::open(config).await.unwrap();
    let after = reopened.agent("main").unwrap();
    assert_eq!(AgentStatus::Idle, after.status);
    assert_eq!(before.turn, after.turn);
    assert_eq!(before.last_output, after.last_output);
    assert_eq!(
        before.usage.unreported_requests + 1,
        after.usage.unreported_requests
    );
    let events = EventStore::replay(&journal).unwrap();
    let finished = facts(&events, "runtime.compaction_finished", "main");
    assert_eq!(1, finished.len());
    assert_eq!(request_id, finished[0]["request_id"]);
    assert_eq!("interrupted", finished[0]["status"]);
    assert!(finished[0]["reason"].as_str().unwrap().contains("reopened"));
    assert!(reopened.restore_context_command("undo", "main").is_err());
    reopened.close().await.unwrap();
    ordinary.assert_hits_async(1).await;
}
