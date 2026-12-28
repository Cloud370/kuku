use std::sync::Arc;

use serde_json::json;

use crate::tool::ToolResultEnvelope;
use crate::tool::builtin::{common::FileScope, read_file_for_executor};

use super::{
    ScriptCall, ScriptOperation, TestHost, WorkspaceScriptLimits, command_output::output_page,
    facts, run,
};

async fn read_files(workspace: Arc<tempfile::TempDir>, code: &str) -> ToolResultEnvelope {
    run(
        code,
        TestHost {
            operations: vec![ScriptOperation::ReadFile],
            callback: move |call: ScriptCall, _| {
                let workspace = workspace.clone();
                async move {
                    read_file_for_executor(
                        &call.args,
                        FileScope::Unprepared(workspace.path()),
                        2 << 20,
                        2 << 20,
                        &|| false,
                    )
                    .0
                }
            },
        },
        WorkspaceScriptLimits::default(),
    )
    .await
}

#[tokio::test]
async fn file_readers_use_one_complete_snapshot_and_keep_raw_page_metadata() {
    let workspace = Arc::new(tempfile::tempdir().unwrap());
    let content = "{\"value\":\"中 🦉\"}\r\n\n";
    std::fs::write(workspace.path().join("data"), content).unwrap();
    std::fs::write(workspace.path().join("empty"), "").unwrap();
    std::fs::write(workspace.path().join("log"), "\x1b[31mred\x1b[0m\r\nend\r").unwrap();
    let result = read_files(
        workspace,
        r#"
        async function lines(file) {
            const values = [];
            for await (const line of file.lines()) values.push(line);
            return values;
        }
        const file = await tools.read_file({path:"data"});
        const empty = await tools.read_file({path:"empty"});
        const log = await tools.read_file({path:"log"});
        return {same:await file.text() === file.result.raw_text, value:(await file.json()).value,
            lines:await lines(file), end:file.result.end_byte, log:await lines(log),
            empty:[await empty.text(),await lines(empty)], keys:Object.keys(file).sort()};
        "#,
    )
    .await;
    assert_eq!("ok", result.status, "{}", result.model_content);
    let recorded = facts(&result);
    assert_eq!(
        json!({
            "same":true, "value":"中 🦉", "lines":[content.trim_end(),""], "end":content.len(),
            "log":["\x1b[31mred\x1b[0m","end\r"], "empty":["",[]], "keys":["result","status","truncated"]
        }),
        recorded.value
    );
    assert_eq!(3, recorded.actions.len());
    assert!(recorded.actions[0].result["raw_text"].is_null());
}

#[tokio::test]
async fn file_readers_reject_partial_views_invalid_utf8_and_byte_overruns() {
    let workspace = Arc::new(tempfile::tempdir().unwrap());
    for (path, content) in [
        ("data", b"1\n2".to_vec()),
        ("invalid", vec![0xff]),
        ("wide", "中".repeat(44_000).into_bytes()),
        ("large", "row\n".repeat(262_145).into_bytes()),
    ] {
        std::fs::write(workspace.path().join(path), content).unwrap();
    }
    let result = read_files(
        workspace,
        r#"
        async function rejected(file) {
            const checks = await Promise.allSettled([file.text(), file.json(), file.lines().next()]);
            return checks.map(check => check.status === "rejected");
        }
        const range = await tools.read_file({path:"data",start_line:1,limit:1});
        const tail = await tools.read_file({path:"data",tail:2});
        const invalid = await tools.read_file({path:"invalid"});
        const wide = await tools.read_file({path:"wide"});
        const large = await tools.read_file({path:"large"});
        return [range.result.raw_text, await rejected(range), await rejected(tail),
            await rejected(invalid), await rejected(wide), await rejected(large)];
        "#,
    )
    .await;
    assert_eq!("ok", result.status, "{}", result.model_content);
    assert_eq!(
        json!([
            "1\n",
            [true, true, true],
            [true, true, true],
            [true, true, true],
            [false, true, true],
            [true, true, false]
        ]),
        facts(&result).value
    );
    assert_eq!(5, facts(&result).actions.len());
}

#[tokio::test]
async fn output_readers_reuse_authorized_pages_and_pin_the_resolved_id() {
    let result = run(
        r#"
        const out = await tools.read_output({name:"data"});
        const [text, data] = await Promise.all([out.text(),out.json()]);
        const lines = [];
        for await (const line of out.lines()) lines.push(line);
        return {text, data, lines, error:await out.text("stderr"), offset:out.result.next_offset};
        "#,
        TestHost {
            operations: vec![ScriptOperation::ReadOutput],
            callback: |call: ScriptCall, _| async move {
                if call.args["name"] == "data" {
                    output_page(0, 12, &[("stdout", b"\"\xe4"), ("stderr", b"err")])
                } else {
                    assert_eq!("capture", call.args["id"]);
                    assert_eq!(5, call.args["offset"]);
                    output_page(5, 12, &[("stdout", b"\xb8\xad\"\r\n"), ("stderr", b"or")])
                }
            },
        },
        WorkspaceScriptLimits::default(),
    )
    .await;
    assert_eq!("ok", result.status, "{}", result.model_content);
    let recorded = facts(&result);
    assert_eq!(
        json!({"text":"\"中\"\r\n","data":"中","lines":["\"中\""],"error":"error","offset":5}),
        recorded.value
    );
    assert_eq!(1, recorded.actions.len());
    assert_eq!(2, recorded.actions[0].result["pages"]);
    assert!(recorded.actions[0].result["segments"].is_null());
}

#[tokio::test]
async fn output_readers_never_treat_partial_or_lossy_pages_as_complete() {
    for case in [
        "incomplete",
        "capture_truncated",
        "cleanup_incomplete",
        "offset",
        "gap",
        "end",
        "lossy",
        "missing_raw",
        "truncated",
    ] {
        let result = run(
            r#"
            const out = await tools.read_output({id:"capture"});
            const checks = await Promise.allSettled([out.text(), out.json(), out.lines().next()]);
            return checks.map(check => check.status);
            "#,
            TestHost {
                operations: vec![ScriptOperation::ReadOutput],
                callback: move |_, _| async move {
                    let mut page = output_page(0, 2, &[("stdout", b"1 ")]);
                    let fields = page.structured.as_mut().unwrap();
                    match case {
                        "incomplete" => fields["complete"] = json!(false),
                        "offset" => fields["offset"] = json!(1),
                        "gap" => fields["segments"][0]["offset"] = json!(1),
                        "end" => fields["total_bytes"] = json!(3),
                        "lossy" => fields["segments"][0]["raw_bytes"] = json!([255, 0]),
                        "missing_raw" => {
                            fields["lossy_utf8"] = json!(true);
                            fields["segments"][0] =
                                json!({"stream":"stdout","offset":0,"bytes":2,"text":"1 "});
                        }
                        "truncated" => page.truncated = true,
                        other => fields[other] = json!(true),
                    }
                    page
                },
            },
            WorkspaceScriptLimits::default(),
        )
        .await;
        assert_eq!("ok", result.status, "{case}: {}", result.model_content);
        assert_eq!(
            json!(["rejected", "rejected", "rejected"]),
            facts(&result).value,
            "{case}"
        );
        assert_eq!(1, facts(&result).actions.len());
    }
}

#[tokio::test]
async fn streamed_files_join_split_lines_and_reject_stale_or_missing_pages() {
    for case in ["ok", "changed", "gap", "stalled", "early"] {
        let result = run(
            r#"
            const file = await tools.read_file({path:"./data",stream:true});
            const lines = [];
            for await (const line of file.lines()) lines.push(line);
            return [lines, await file.text(), file.result.end_byte];
            "#,
            TestHost {
                operations: vec![ScriptOperation::ReadFile],
                callback: move |call: ScriptCall, _| async move {
                    let (offset, text) = if call.args.get("byte_offset").is_none() {
                        assert_eq!(json!({"path":"./data","stream":true}), call.args);
                        (0, "中\r")
                    } else {
                        assert_eq!(
                            json!({"path":"data","stream":true,"byte_offset":4,"stream_version":"v1"}),
                            call.args
                        );
                        (4, "\n\nlast")
                    };
                    let end = offset + text.len();
                    let mut fields = json!({
                        "kind":"file_stream", "path":"data", "stream_version":"v1",
                        "start_byte":offset, "end_byte":end, "size_bytes":10, "has_more":end < 10,
                        "raw_text":text, "is_full_file_snapshot":false, "read_by":"executor",
                    });
                    if offset != 0 {
                        match case {
                            "changed" => fields["stream_version"] = json!("v2"),
                            "gap" => fields["start_byte"] = json!(5),
                            "stalled" => {
                                fields["end_byte"] = json!(4);
                                fields["raw_text"] = json!("");
                                fields["has_more"] = json!(true);
                            }
                            "early" => fields["size_bytes"] = json!(11),
                            _ => {}
                        }
                    }
                    ToolResultEnvelope::ok("read file stream", "", fields)
                },
            },
            WorkspaceScriptLimits::default(),
        )
        .await;
        if case == "ok" {
            assert_eq!("ok", result.status, "{}", result.model_content);
            assert_eq!(
                json!([["中", "", "last"], "中\r\n\nlast", 4]),
                facts(&result).value
            );
        } else {
            assert_eq!("error", result.status, "{case}");
            assert!(
                result
                    .model_content
                    .contains("file changed or stream has a gap")
            );
        }
        assert_eq!(2, facts(&result).actions.len(), "{case}");
    }
}
