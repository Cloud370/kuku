use std::sync::Arc;

use serde_json::{Value, json};

use crate::OutputRead;
use crate::tool::ToolResultEnvelope;
use crate::tool::builtin::run_command::{CommandCapture, output::OutputLimits, run_command_to};

use super::{
    ScriptCall, ScriptExecution, ScriptOperation, TestHost, WorkspaceScriptLimits, facts, run,
};

#[tokio::test]
async fn command_readers_use_the_authorized_short_capture_and_keep_its_reference() {
    let workspace = Arc::new(tempfile::tempdir().unwrap());
    let capture = workspace.clone();
    let result = run(
        r#"
        const run = await tools.run_command({});
        const lines = [];
        for await (const line of run.stderr.lines()) lines.push(line);
        return {exit:run.exit_code, output:await run.stdout.json(), lines, id:run.output_ref.id,
            stdout:run.stdout, stderr:run.stderr, text:await run.stdout.text()};
        "#,
        TestHost {
            operations: vec![ScriptOperation::RunCommand],
            callback: move |_, execution: Arc<ScriptExecution>| {
                let workspace = workspace.clone();
                async move {
                    let (program, args) = if cfg!(windows) {
                        ("powershell.exe", vec!["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", r#"[Console]::Out.Write('{"value":7}'); [Console]::Error.Write("note`r`nlast"); exit 7"#])
                    } else {
                        ("sh", vec!["-c", r#"printf '{"value":7}'; printf 'note\r\nlast' >&2; exit 7"#])
                    };
                    run_command_to(
                        &json!({"program":program, "args":args, "cwd":workspace.path().canonicalize().unwrap(), "timeout":10}),
                        workspace.path(),
                        None,
                        Some(execution.cancellation()),
                        CommandCapture::script(
                            workspace.path(),
                            "capture",
                            OutputLimits::default(),
                            execution.limits.host_bytes,
                        ),
                    ).await
                }
            },
        },
        WorkspaceScriptLimits::default(),
    ).await;
    assert_eq!("ok", result.status, "{}", result.model_content);
    let facts = facts(&result);
    assert_eq!(
        json!({"exit":7, "output":{"value":7}, "lines":["note","last"], "id":"capture",
            "stdout": {"stream":"stdout","bytes":11,"capture_complete":true,"output_ref":{"id":"capture","offset":0,"bytes":21}},
            "stderr": {"stream":"stderr","bytes":10,"capture_complete":true,"output_ref":{"id":"capture","offset":0,"bytes":21}},
            "text":"{\"value\":7}"}),
        facts.value
    );
    assert_eq!(1, facts.actions.len());
    let observed = &facts.actions[0].result;
    assert_eq!("capture", observed["output_ref"]["id"]);
    assert_eq!(true, observed["capture_complete"]);
    assert!(observed.get("inline_pipes").is_none());
    assert_eq!("", observed["output_preview"]);
    assert_eq!(1, std::fs::read_dir(capture.path()).unwrap().count());
    let saved = crate::tool::builtin::run_command::output::read_output(
        capture.path(),
        "capture",
        OutputRead::default(),
    )
    .unwrap();
    assert_eq!(21, saved.total_bytes);
}

#[tokio::test]
async fn returning_a_stream_does_not_depend_on_the_other_pipe_or_fetch_text() {
    let result = run(
        r#"
        const small = await tools.run_command({program:'small'});
        const large = await tools.run_command({program:'large'});
        return [small.stdout, large.stdout, small.stdout.bytes, await small.stdout.text()];
        "#,
        TestHost {
            operations: vec![ScriptOperation::RunCommand],
            callback: |call: ScriptCall, _| async move {
                match call.args["program"].as_str().unwrap() {
                    "small" => command(2, 0, true, json!({"stdout":[111,107],"stderr":[]})),
                    "large" => command(2, 65536, true, Value::Null),
                    _ => panic!("unexpected action"),
                }
            },
        },
        WorkspaceScriptLimits::default(),
    )
    .await;
    assert_eq!("ok", result.status, "{}", result.model_content);
    let facts = facts(&result);
    assert_eq!(2, facts.actions.len());
    for (index, total) in [2, 65538].into_iter().enumerate() {
        assert_eq!(
            json!({
                "stream":"stdout","bytes":2,"capture_complete":true,
                "output_ref":{"id":"capture","offset":0,"bytes":total}
            }),
            facts.value[index]
        );
    }
    assert_eq!(2, facts.value[2]);
    assert_eq!("ok", facts.value[3]);
}

#[tokio::test]
async fn command_readers_reassemble_interleaved_utf8_across_authorized_pages() {
    let result = run(
        r#"
        const run = await tools.run_command({program:'fixture'});
        const lines = [];
        for await (const line of run.stderr.lines()) lines.push(line);
        return {exit:run.exit_code, text:await run.stdout.text(), lines};
        "#,
        TestHost {
            operations: vec![ScriptOperation::RunCommand, ScriptOperation::ReadOutput],
            callback: |call: ScriptCall, _| async move {
                let (first, last) = (
                    [("stdout", b"hi \xe4".as_slice()), ("stderr", b"war")],
                    [
                        ("stdout", b"\xb8\xad\r\n".as_slice()),
                        ("stderr", b"n\r\nlast"),
                    ],
                );
                match call.op {
                    ScriptOperation::RunCommand => command(8, 10, true, Value::Null),
                    ScriptOperation::ReadOutput => {
                        assert_eq!("capture", call.args["id"]);
                        assert_eq!(65536, call.args["limit"]);
                        let offset = call.args["offset"].as_u64().unwrap();
                        let parts = if offset == 0 { &first } else { &last };
                        output_page(offset, 18, parts)
                    }
                    _ => panic!("unexpected workspace action"),
                }
            },
        },
        WorkspaceScriptLimits::default(),
    )
    .await;
    assert_eq!("ok", result.status, "{}", result.model_content);
    assert_eq!(
        json!({"exit":3, "text":"hi 中\r\n", "lines":["warn","last"]}),
        facts(&result).value
    );
}

#[tokio::test]
async fn command_failures_throw_and_incomplete_or_invalid_captures_reject_readers() {
    let result = run(
        r#"
        async function errorFor(action) {
            try { await action(); } catch (error) {
                return {name:error.name, message:error.message, tool:error.tool, status:error.status,
                    termination:error.termination, program:error.program, id:error.output_ref?.id};
            }
            throw new Error("expected a rejection");
        }
        const missing = await errorFor(() => tools.run_command({program:'missing'}));
        const cancelled = await errorFor(() => tools.run_command({program:'cancelled'}));
        const partial = await tools.run_command({program:'partial'});
        const invalid = await tools.run_command({program:'invalid'});
        const binary = await tools.run_command({program:'binary'});
        const retained = await tools.run_command({program:'retained'});
        return [missing, cancelled, await errorFor(() => partial.stdout.json()),
            await errorFor(async () => { for await (const line of partial.stdout.lines()) {} }),
            await errorFor(() => invalid.stdout.json()), await errorFor(() => binary.stdout.text()),
            await errorFor(() => retained.stdout.text()),
            {partial:partial.stdout, binary:binary.stdout, retained:retained.stdout, empty:retained.stderr}];
        "#,
        TestHost {
            operations: vec![ScriptOperation::RunCommand],
            callback: |call: ScriptCall, _| async move {
                match call.args["program"].as_str().unwrap() {
                    "missing" => {
                        let mut missing = ToolResultEnvelope::error("program missing", "could not start missing program");
                        missing.structured = Some(json!({
                            "termination":"program_missing", "invocation":{"program":"missing"},
                            "output_ref":{"id":"capture","offset":0,"bytes":0}
                        }));
                        missing
                    }
                    "cancelled" => {
                        let mut cancelled = ToolResultEnvelope::cancelled("command cancelled");
                        cancelled.structured = Some(json!({"termination":"cancelled"}));
                        cancelled
                    }
                    "partial" => command(4, 0, false, Value::Null),
                    "invalid" => command(1, 0, true, json!({"stdout":[125]})),
                    "binary" => command(2, 0, true, json!({"stdout":[0, 255]})),
                    "retained" => command(2500, 0, true, Value::Null),
                    _ => panic!("unsupported program"),
                }
            },
        },
        WorkspaceScriptLimits::default(),
    ).await;
    assert_eq!("ok", result.status, "{}", result.model_content);
    let returned = facts(&result).value;
    assert_eq!("run_command", returned[0]["tool"]);
    assert_eq!("error", returned[0]["status"]);
    assert_eq!("program_missing", returned[0]["termination"]);
    assert_eq!("missing", returned[0]["program"]);
    assert_eq!("capture", returned[0]["id"]);
    assert!(
        returned[0]["message"]
            .as_str()
            .unwrap()
            .contains("could not start missing program")
    );
    assert_eq!("cancelled", returned[1]["status"]);
    assert_eq!("cancelled", returned[1]["termination"]);
    assert!(returned[1].get("program").is_none());
    assert!(
        returned[1]["message"]
            .as_str()
            .unwrap()
            .contains("command cancelled")
    );
    for index in [2, 3] {
        assert!(
            returned[index]["message"]
                .as_str()
                .unwrap()
                .contains("capture is incomplete")
        );
        assert_eq!("capture", returned[index]["id"]);
    }
    assert_eq!("SyntaxError", returned[4]["name"]);
    assert!(
        returned[5]["message"]
            .as_str()
            .unwrap()
            .contains("could not be decoded losslessly")
    );
    assert!(
        returned[6]["message"]
            .as_str()
            .unwrap()
            .contains("tools.read_output is required")
    );
    assert_eq!("capture", returned[6]["id"]);
    for (key, bytes, complete) in [
        ("partial", 4, false),
        ("binary", 2, true),
        ("retained", 2500, true),
    ] {
        assert_eq!(
            json!({
                "stream":"stdout", "bytes":bytes, "capture_complete":complete,
                "output_ref":{"id":"capture", "offset":0, "bytes":bytes}
            }),
            returned[7][key]
        );
    }
    assert_eq!(
        json!({"stream":"stderr","bytes":0,"capture_complete":true,"output_ref":{"id":"capture","offset":0,"bytes":2500}}),
        returned[7]["empty"]
    );
    assert_eq!(6, facts(&result).actions.len());
}

#[tokio::test]
async fn uncaught_start_failure_keeps_its_program_after_compacting_host_facts() {
    let result = run(
        "await tools.run_command({program:'fixture-program'});",
        TestHost {
            operations: vec![ScriptOperation::RunCommand],
            callback: |_, _| async {
                let mut error = ToolResultEnvelope::error("start failed", "program could not start");
                error.structured = Some(json!({
                    "termination":"start_failed", "started":false,
                    "invocation":{"program":"fixture-program", "args":["private-argument".repeat(1024)]},
                    "output_ref":{"id":"unused-capture","offset":0,"bytes":1}
                }));
                error
            },
        },
        WorkspaceScriptLimits::default(),
    ).await;
    assert_eq!("error", result.status);
    let row: Value = result
        .model_content
        .lines()
        .find_map(|line| serde_json::from_str(line).ok())
        .expect("launch failure recovery evidence");
    assert_eq!(
        json!({"action":"action_1","tool":"run_command","program":"fixture-program",
        "termination":"start_failed","started":false}),
        row
    );
    assert!(!result.model_content.contains("private-argument"));
    assert_eq!(
        "fixture-program",
        facts(&result).actions[0].result["program"]
    );
}

#[tokio::test]
async fn returned_inline_command_text_counts_against_the_script_result_budget() {
    let result = run(
        r#"const run = await tools.run_command({}); return await run.stdout.text();"#,
        TestHost {
            operations: vec![ScriptOperation::RunCommand],
            callback: |_, _| async {
                let bytes = vec![b'x'; 128];
                command(128, 0, true, json!({"stdout":bytes}))
            },
        },
        WorkspaceScriptLimits {
            result_bytes: 128,
            ..WorkspaceScriptLimits::default()
        },
    )
    .await;
    assert_eq!("error", result.status);
    assert!(
        result
            .model_content
            .contains("script result exceeds 128 bytes")
    );
    assert_eq!(1, facts(&result).actions.len());
    assert_eq!(
        "capture",
        facts(&result).actions[0].result["output_ref"]["id"]
    );
}

#[tokio::test]
async fn complete_readers_reject_oversized_text_and_lines() {
    const TEXT_BYTES: u64 = 1024 * 1024 + 1;
    let result = run(
        r#"
        const run = await tools.run_command({program:'fixture'});
        let textFailure, lineFailure;
        try { await run.stdout.text(); } catch (error) { textFailure = error.message; }
        try { for await (const line of run.stdout.lines()) throw new Error("unexpected line"); }
        catch (error) { lineFailure = error.message; }
        return {textFailure, lineFailure};
        "#,
        TestHost {
            operations: vec![ScriptOperation::RunCommand, ScriptOperation::ReadOutput],
            callback: |call: ScriptCall, _| async move {
                match call.op {
                    ScriptOperation::RunCommand => command(TEXT_BYTES, 0, true, Value::Null),
                    ScriptOperation::ReadOutput => {
                        let offset = call.args["offset"].as_u64().unwrap();
                        let limit = call.args["limit"].as_u64().unwrap();
                        assert!(offset + limit <= TEXT_BYTES);
                        let body = vec![b'x'; limit as usize];
                        output_page(offset, TEXT_BYTES, &[("stdout", &body)])
                    }
                    _ => panic!("unexpected workspace action"),
                }
            },
        },
        WorkspaceScriptLimits::default(),
    )
    .await;
    assert_eq!("ok", result.status, "{}", result.model_content);
    let returned = facts(&result).value;
    assert!(
        returned["textFailure"]
            .as_str()
            .unwrap()
            .contains("text exceeds 1048576 bytes")
    );
    assert!(
        returned["lineFailure"]
            .as_str()
            .unwrap()
            .contains("line exceeds 131072 bytes")
    );
}

#[test]
fn nested_command_title_rejection_points_to_the_outer_tool_call() {
    let workspace = tempfile::tempdir().unwrap();
    let direct = crate::tool::registry::run_command_definition();
    let methods = super::super::method_definitions(|op| {
        (op == ScriptOperation::RunCommand).then(|| direct.clone())
    });
    let command = methods
        .iter()
        .find(|tool| tool.name == "run_command")
        .unwrap();
    let mut args = json!({"program":"python3", "title":"Check fixture"});
    let rejected = crate::tool::builtin::run_command::prepare_command_args(
        &mut args,
        workspace.path(),
        command,
    )
    .unwrap_err();
    assert!(rejected.model_content.contains("run_js({title, code})"));
    assert!(
        command
            .description
            .contains("Set title on the outer run_js call")
    );
    crate::tool::builtin::run_command::prepare_command_args(&mut args, workspace.path(), &direct)
        .unwrap();
    assert_eq!("Check fixture", args["title"]);
}

#[test]
fn model_definition_advertises_only_selected_script_methods() {
    let mut tools = crate::tool::registry::session_registry(false);
    tools.retain(|tool| tool.name == "read_file");
    tools.push(super::super::definition());
    super::super::describe_selected_tools(&mut tools);
    let script = tools.iter().find(|tool| tool.name == "run_js").unwrap();
    for phrase in ["No import, require", "setTimeout", "clearTimeout", "tail:N"] {
        assert!(script.description.contains(phrase), "{phrase}");
    }
    assert!(!script.description.contains("QuickJS"));
    for field in [
        "tools.read_file(",
        "raw_text",
        "content_hash",
        "stream:true",
    ] {
        assert!(script.description.contains(field), "{field}");
    }
    assert!(
        script
            .description
            .contains("If a single action has a matching direct tool")
    );
    assert!(!script.description.contains("Read example:"));
    assert!(script.description.contains("tools.create_output("));
    assert!(!script.description.contains("result."));
    assert!(!script.description.contains("run_command"));
    assert!(!script.description.contains("tools.read_output("));
    assert!(script.description.contains(".text()"));
    assert!(!script.description.contains("search_output"));
    assert!(!script.description.contains("write_file"));
    assert_eq!(
        "boolean",
        script.input_schema["properties"]["background"]["type"]
    );

    let mut script_only = [super::super::definition()];
    super::super::describe_selected_tools(&mut script_only);
    let description = &script_only[0].description;
    assert!(description.contains("If a single action has a matching direct tool"));
    assert!(description.contains("tools.create_output("));
    assert!(!description.contains("read_file("));
}

fn command_registry() -> Arc<[crate::tool::ToolDefinition]> {
    let mut tools = vec![
        crate::tool::registry::run_command_definition(),
        super::super::definition(),
    ];
    super::super::describe_selected_tools(&mut tools);
    tools.into()
}

#[test]
fn managed_cli_prefix_survives_direct_and_script_command_descriptions() {
    let root = tempfile::tempdir().unwrap();
    let data_dir = root.path().join("service data");
    let program = root.path().join("CLI path 空格").join("kuku");
    let catalog = crate::builtin_prompt_catalog();
    let definitions = |cli: Option<&std::path::Path>| {
        let mut options =
            crate::SessionOptions::new(root.path(), &data_dir, crate::config::test_config());
        options.managed_cli = cli.map(std::path::Path::to_owned);
        let mut tools = command_registry();
        options.bind_config_cli(&mut tools, &catalog).unwrap();
        tools
    };
    let managed = definitions(Some(program.as_path()));
    assert!(
        managed[1]
            .description
            .contains("tools.run_command({program,args?,cwd?,timeout?})")
    );
    assert!(!managed[1].description.contains("Command example:"));
    let methods = super::super::method_definitions(|op| {
        managed.iter().find(|tool| tool.name == op.name()).cloned()
    });
    let nested = methods
        .iter()
        .find(|tool| tool.name == "run_command")
        .unwrap();
    for description in [
        managed[0].input_schema["properties"]["program"]["description"]
            .as_str()
            .unwrap(),
        managed[1].description.as_str(),
        nested.description.as_str(),
    ] {
        let (_, prefix) = description
            .split_once("Kuku config invocation prefix: ")
            .unwrap();
        let got = serde_json::Deserializer::from_str(prefix)
            .into_iter::<serde_json::Value>()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(
            got,
            serde_json::json!({
                "program": program,
                "args": ["--require-build", crate::BUILD_VERSION, "--data-dir", data_dir],
            })
        );
        for operation in [
            "config validate",
            "config models --discover",
            "config test",
            "--config PATH",
        ] {
            assert!(description.contains(operation), "{operation}");
        }
    }
    for no_cli in [None, Some(std::path::Path::new("kuku"))] {
        let tools = definitions(no_cli);
        let script = &tools[1].description;
        assert!(!script.contains("Kuku config invocation prefix:"));
        assert!(script.contains("No managed kuku CLI is declared."));
        assert!(script.contains("do not guess a binary from PATH"));
    }
}

#[test]
fn frozen_config_cli_guidance_is_shared_across_steps_jobs_and_recovery() {
    let root = tempfile::tempdir().unwrap();
    let mut options =
        crate::SessionOptions::new(root.path(), root.path(), crate::config::test_config());
    options.managed_cli = Some(root.path().join("{{ literal }}").join("kuku.exe"));
    options.prompts_dir = Some(root.path().to_owned());
    let tools_dir = root.path().join("tools");
    std::fs::create_dir(&tools_dir).unwrap();
    let template = tools_dir.join("config-cli.md");
    std::fs::write(
        &template,
        "Host guidance\n\n{% if invocation %}Exact {{ invocation }}{% else %}Unavailable{% endif %}",
    ).unwrap();
    let catalog = crate::PromptCatalog::load_from_dir(root.path()).unwrap();
    let mut registry = command_registry();
    options.bind_config_cli(&mut registry, &catalog).unwrap();
    let job = Arc::clone(&registry);
    options.bind_config_cli(&mut registry, &catalog).unwrap();
    assert!(Arc::ptr_eq(&registry, &job));
    let methods = super::super::method_definitions(|op| {
        registry.iter().find(|tool| tool.name == op.name()).cloned()
    });
    let command = methods
        .iter()
        .find(|tool| tool.name == "run_command")
        .unwrap();
    let program = &registry[0].input_schema["properties"]["program"];
    assert_eq!(program, &command.input_schema["properties"]["program"]);
    for text in [
        program["description"].as_str().unwrap(),
        registry[1].description.as_str(),
        command.description.as_str(),
    ] {
        assert_eq!(1, text.matches("Host guidance").count());
        assert!(text.contains("Exact {") && text.contains("{{ literal }}"));
        assert!(!text.contains("Kuku config invocation prefix"));
    }

    let frozen = serde_json::to_value(&catalog).unwrap();
    std::fs::write(template, "{{ undefined_after_reopen }}").unwrap();
    let mut restored = command_registry();
    let reopened = serde_json::from_value(frozen).unwrap();
    options.bind_config_cli(&mut restored, &reopened).unwrap();
    for (reviewed, resumed) in job.iter().zip(restored.iter()) {
        assert_eq!(
            crate::util::json::fingerprint(reviewed).unwrap(),
            crate::util::json::fingerprint(resumed).unwrap(),
        );
    }
    options.data_dir = "relative".into();
    let mut unavailable = command_registry();
    options.bind_config_cli(&mut unavailable, &catalog).unwrap();
    assert!(unavailable[1].description.contains("Unavailable"));
    assert!(!unavailable[1].description.contains("{{ literal }}"));
    for (reviewed, changed) in job.iter().zip(unavailable.iter()) {
        assert_ne!(
            crate::util::json::fingerprint(reviewed).unwrap(),
            crate::util::json::fingerprint(changed).unwrap(),
        );
    }
}

#[test]
fn config_cli_template_is_checked_only_when_run_command_is_selected() {
    let options = crate::SessionOptions::new(".", ".", crate::config::test_config());
    let mut catalog = crate::builtin_prompt_catalog();
    catalog.tools.get_mut("config-cli").unwrap().text = "{{ unknown }}".into();
    let mut script_only: Arc<[_]> = vec![super::super::definition()].into();
    options.bind_config_cli(&mut script_only, &catalog).unwrap();
    let mut direct: Arc<[_]> = vec![crate::tool::registry::run_command_definition()].into();
    let error = options.bind_config_cli(&mut direct, &catalog).unwrap_err();
    assert!(error.to_string().contains("tools/config-cli.md"));
}

#[tokio::test]
async fn complete_retained_text_rejects_growing_lossy_and_oversized_captures() {
    for (case, expected) in [
        ("growing", "capture is incomplete"),
        ("lossy", "could not be decoded losslessly"),
        ("oversized", "text exceeds 1048576 bytes"),
    ] {
        let result = run(
            r#"return await (await tools.read_output({id:"capture"})).text();"#,
            TestHost {
                operations: vec![ScriptOperation::ReadOutput],
                callback: move |_, _| async move {
                    match case {
                        "growing" => {
                            let mut page = output_page(0, 1, &[("stdout", b"x")]);
                            page.structured.as_mut().unwrap()["complete"] = json!(false);
                            page
                        }
                        "lossy" => output_page(0, 2, &[("stdout", b"\xff\0")]),
                        _ => {
                            let bytes = crate::tool::run_js::MAX_OUTPUT_TEXT_BYTES + 1;
                            ToolResultEnvelope::ok("read retained output", "", json!({
                                "output_id":"capture", "offset":0,"next_offset":bytes,"total_bytes":bytes,
                                "complete":true,"has_more":false,
                                "segments":[{"stream":"stdout","offset":0,"bytes":bytes,"text":"x".repeat(bytes)}],
                            }))
                        }
                    }
                },
            },
            WorkspaceScriptLimits::default(),
        )
        .await;
        assert_eq!("error", result.status, "{case}: {}", result.model_content);
        assert!(
            result.model_content.contains(expected),
            "{}",
            result.model_content
        );
    }
}

fn command(stdout: u64, stderr: u64, complete: bool, inline: Value) -> ToolResultEnvelope {
    ToolResultEnvelope::ok(
        "exited",
        "",
        json!({
            "termination":"exited", "exit_code":3, "capture_complete":complete,
            "output_ref":{"id":"capture","offset":0,"bytes":stdout+stderr},
            "stdout_bytes":stdout, "stderr_bytes":stderr, "inline_pipes":inline,
        }),
    )
}

pub(super) fn output_page(offset: u64, total: u64, parts: &[(&str, &[u8])]) -> ToolResultEnvelope {
    let mut next_offset = offset;
    let segments = parts.iter().map(|(stream, bytes)| {
        let raw = json!({"stream":stream, "offset":next_offset, "bytes":bytes.len(), "raw_bytes":bytes});
        next_offset += bytes.len() as u64;
        raw
    }).collect::<Vec<_>>();
    ToolResultEnvelope::ok(
        "read retained output",
        "",
        json!({
            "output_id":"capture", "offset":offset, "next_offset":next_offset,
            "total_bytes":total, "segments":segments, "has_more":next_offset<total,
            "complete":true, "capture_truncated":false, "cleanup_incomplete":false,
        }),
    )
}
