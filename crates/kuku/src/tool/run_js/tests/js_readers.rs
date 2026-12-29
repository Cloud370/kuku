use std::sync::Arc;

use serde_json::json;

use crate::tool::ToolResultEnvelope;
use crate::tool::builtin::common::{FileScope, ReadBy, content_hash};
use crate::tool::builtin::{find_files, read_file_for_executor, search_text_for_executor};

use super::{
    ScriptCall, ScriptOperation, TestHost, WorkspaceScriptLimits, command_output::output_page,
    facts, run,
};

async fn read_workspace(
    workspace: Arc<tempfile::TempDir>,
    file_bytes: usize,
    code: &str,
) -> ToolResultEnvelope {
    run(
        code,
        TestHost {
            operations: vec![
                ScriptOperation::ReadFile,
                ScriptOperation::FindFiles,
                ScriptOperation::SearchText,
            ],
            callback: move |call: ScriptCall, _| {
                let workspace = workspace.clone();
                async move {
                    let scope = FileScope::Unprepared(workspace.path());
                    let args = &call.args;
                    match call.op {
                        ScriptOperation::ReadFile => {
                            read_file_for_executor(args, scope, file_bytes, 2 << 20, &|| false).0
                        }
                        ScriptOperation::FindFiles => {
                            find_files(args, scope, ReadBy::Executor, Default::default(), &|| false)
                        }
                        ScriptOperation::SearchText => {
                            search_text_for_executor(args, scope, Default::default(), &|| false)
                        }
                        _ => panic!("unexpected host call"),
                    }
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
    let result = read_workspace(
        workspace,
        2 << 20,
        r#"
        async function lines(file) {
            const values = [];
            for await (const line of file.lines()) values.push(line);
            return values;
        }
        const file = await tools.read_file({path:"data"});
        const empty = await tools.read_file({path:"empty"});
        const log = await tools.read_file({path:"log"});
        return {same:await file.text() === file.raw_text, value:(await file.json()).value,
            lines:await lines(file), end:file.end_byte, log:await lines(log),
            empty:[await empty.text(),await lines(empty)], hash:file.content_hash};
        "#,
    )
    .await;
    assert_eq!("ok", result.status, "{}", result.model_content);
    let recorded = facts(&result);
    assert_eq!(
        json!({
            "same":true, "value":"中 🦉", "lines":[content.trim_end(),""], "end":content.len(),
            "log":["\x1b[31mred\x1b[0m","end\r"], "empty":["",[]], "hash":content_hash(content.as_bytes())
        }),
        recorded.value
    );
    assert_eq!(3, recorded.actions.len());
    assert!(recorded.actions[0].result["raw_text"].is_null());
}

#[tokio::test]
async fn json_readers_locate_syntax_errors_and_preserve_stack_errors() {
    let workspace = Arc::new(tempfile::tempdir().unwrap());
    std::fs::write(workspace.path().join("bad.json"), "[}").unwrap();
    let deep = format!("{}0{}", "[".repeat(32_768), "]".repeat(32_768));
    std::fs::write(workspace.path().join("deep.json"), deep).unwrap();

    let invalid = read_workspace(
        workspace.clone(),
        2 << 20,
        "const file = await tools.read_file({path:'bad.json'});\nreturn file.json();",
    )
    .await;
    assert_eq!("error", invalid.status);
    assert!(
        invalid.model_content.contains("Invalid JSON in bad.json")
            && invalid.model_content.contains("script line 2, column "),
        "{}",
        invalid.model_content
    );

    let deep = read_workspace(
        workspace,
        2 << 20,
        r#"
        const file = await tools.read_file({path:"deep.json"});
        try { await file.json(); } catch (error) { return error.name; }
        "#,
    )
    .await;
    assert_eq!("ok", deep.status, "{}", deep.model_content);
    assert_eq!(facts(&deep).value, json!("RangeError"));
}

#[tokio::test]
async fn default_reads_reject_truncation_and_explicit_ranges_never_offer_full_readers() {
    let workspace = Arc::new(tempfile::tempdir().unwrap());
    std::fs::write(workspace.path().join("data"), "1\n2").unwrap();
    std::fs::write(workspace.path().join("short"), "1").unwrap();
    let result = read_workspace(
        workspace,
        2,
        r#"
        const [full] = await Promise.allSettled([tools.read_file({path:"data"})]);
        const pages = [
            await tools.read_file({path:"data",start_line:1}),
            await tools.read_file({path:"data",limit:1}),
            await tools.read_file({path:"data",tail:1}),
            await tools.read_file({path:"short",start_line:1,limit:1}),
        ];
        return {
            hint:full.reason.message,
            pages:pages.map(p => [p.raw_text,p.start_byte,p.end_byte,p.truncated]),
            next:pages[0].next_start_line,
            version:pages[1].content_hash,
            full:pages[1].is_full_file_snapshot,
            tailHash:"content_hash" in pages[2],
            readers:pages.some(p => "text" in p || "json" in p || "lines" in p),
        };
        "#,
    )
    .await;
    assert_eq!("ok", result.status, "{}", result.model_content);
    let recorded = facts(&result);
    let value = recorded.value;
    let hint = value["hint"].as_str().unwrap().replace(' ', "");
    assert!(hint.contains("stream:true"), "{hint}");
    assert_eq!(
        json!([
            ["1\n", 0, 2, true],
            ["1\n", 0, 2, false],
            ["2", 2, 3, false],
            ["1", 0, 1, false]
        ]),
        value["pages"]
    );
    assert_eq!(2, value["next"]);
    assert_eq!(content_hash(b"1\n2"), value["version"]);
    assert_eq!(false, value["full"]);
    assert_eq!(false, value["tailHash"]);
    assert_eq!(false, value["readers"]);
    assert_eq!(5, recorded.actions.len());
    assert_eq!(
        super::WorkspaceScriptActionStatus::Error,
        recorded.actions[0].status
    );
}

#[tokio::test]
async fn file_readers_reject_invalid_utf8_and_enforce_byte_limits_independently() {
    let workspace = Arc::new(tempfile::tempdir().unwrap());
    for (path, content) in [
        ("invalid", vec![0xff]),
        ("wide", "中".repeat(44_000).into_bytes()),
        ("large", "row\n".repeat(262_145).into_bytes()),
    ] {
        std::fs::write(workspace.path().join(path), content).unwrap();
    }
    let result = read_workspace(
        workspace,
        2 << 20,
        r#"
        async function rejected(file) {
            const checks = await Promise.allSettled([file.text(), file.json(), file.lines().next()]);
            return checks.map(check => check.status === "rejected");
        }
        const [invalid] = await Promise.allSettled([tools.read_file({path:"invalid"})]);
        const wide = await tools.read_file({path:"wide"});
        const large = await tools.read_file({path:"large"});
        return [invalid.status,invalid.reason.tool,await rejected(wide),await rejected(large)];
        "#,
    )
    .await;
    assert_eq!("ok", result.status, "{}", result.model_content);
    assert_eq!(
        json!([
            "rejected",
            "read_file",
            [false, true, true],
            [true, true, false]
        ]),
        facts(&result).value
    );
}

#[tokio::test]
async fn searches_return_string_paths_and_explicit_pages_even_when_the_host_marks_truncation() {
    let workspace = Arc::new(tempfile::tempdir().unwrap());
    for path in ["a.txt", "b.txt"] {
        std::fs::write(workspace.path().join(path), "match").unwrap();
    }
    let result = read_workspace(
        workspace,
        2 << 20,
        r#"
        const first = await tools.find_files({limit:1});
        const second = await tools.find_files({after:first.next_after});
        const page = await tools.search_text({pattern:"match",limit:1});
        const empty = await tools.search_text({pattern:"absent"});
        return {
            paths:[...first.paths,...second.paths],
            files:[first.scan_complete,first.has_more,first.next_after,second.has_more],
            matches:[page.scan_complete,page.has_more,page.next_offset,page.matches.length,page.total_match_count],
            empty:[empty.matches,empty.total_match_count,empty.has_more],
        };
        "#,
    )
    .await;
    assert_eq!("ok", result.status, "{}", result.model_content);
    let recorded = facts(&result);
    assert_eq!(
        json!({
            "paths":["a.txt","b.txt"],"files":[true,true,"a.txt",false],
            "matches":[true,true,1,1,2],"empty":[[],0,false],
        }),
        recorded.value
    );
    assert_eq!(4, recorded.actions.len());
    assert!(recorded.actions[0].truncated && recorded.actions[2].truncated);
}

#[tokio::test]
async fn output_readers_reuse_authorized_pages_and_pin_the_resolved_id() {
    let result = run(
        r#"
        async function collect(items) {
            const values = [];
            for await (const item of items) values.push(item);
            return values;
        }
        const out = await tools.read_output({name:"data"});
        const [text,data] = await Promise.all([out.text(),out.json()]);
        const pages = await collect(out.chunks());
        const records = await collect(out.line_records());
        return {
            text,data,lines:await collect(out.lines()),
            stderr:[await out.text("stderr"),await out.json("stderr"),await collect(out.lines("stderr"))],
            chunks:pages.map(p => [p.offset,p.next_offset,Array.from(p.segments[0].raw_bytes)]),
            records:records.map(r => [r.text,r.stream,r.offset,r.next_offset,r.bytes,r.lossy_utf8]),
            selected:(await collect(out.line_records("stderr"))).map(r => r.text),
        };
        "#,
        TestHost {
            operations: vec![ScriptOperation::ReadOutput],
            callback: |call: ScriptCall, _| async move {
                if call.id == "action_1" {
                    assert_eq!("data", call.args["name"]);
                    output_page(0, 10, &[("stdout", b"\"\xe4"), ("stderr", b"42\n")])
                } else {
                    assert_eq!("capture", call.args["id"]);
                    assert_eq!(5, call.args["offset"]);
                    output_page(5, 10, &[("stdout", b"\xb8\xad\"\r\n")])
                }
            },
        },
        WorkspaceScriptLimits::default(),
    )
    .await;
    assert_eq!("ok", result.status, "{}", result.model_content);
    let recorded = facts(&result);
    assert_eq!(
        json!({
            "text":"\"中\"\r\n","data":"中","lines":["\"中\""],"stderr":["42\n",42,["42"]],
            "chunks":[[0,5,[34,228]],[5,10,[184,173,34,13,10]]],
            "records":[["42","stderr",2,5,3,false],["\"中\"","stdout",0,10,7,false]],
            "selected":["42"],
        }),
        recorded.value
    );
    // The whole readers share one continuation. Each diagnostic iterator may
    // fetch that continuation again, but none may resolve the name twice.
    assert!(recorded.actions.len() <= 4);
    assert_eq!(2, recorded.actions[0].result["pages"]);
    assert_eq!(10, recorded.actions[0].result["next_offset"]);
    assert!(recorded.actions[0].result["segments"].is_null());
    assert_eq!(0, recorded.not_dispatched);
}

#[tokio::test]
async fn explicit_output_ranges_only_return_byte_pages_even_at_offset_zero() {
    let result = run(
        r#"
        const pages = [
            await tools.read_output({id:"capture",offset:0}),
            await tools.read_output({id:"capture",limit:1}),
        ];
        return {
            names:Object.getOwnPropertyNames(tools).sort(),
            pages:pages.map(p => [p.segments[0].bytes,p.next_offset,p.has_more,
                ["text","json","lines","chunks","line_records"].some(key => key in p)]),
        };
        "#,
        TestHost {
            operations: vec![ScriptOperation::ReadOutput],
            callback: |call: ScriptCall, _| async move {
                if call.args["limit"] == 1 {
                    output_page(0, 2, &[("stdout", b"x")])
                } else {
                    assert_eq!(0, call.args["offset"]);
                    output_page(0, 2, &[("stdout", b"xy")])
                }
            },
        },
        WorkspaceScriptLimits::default(),
    )
    .await;
    assert_eq!("ok", result.status, "{}", result.model_content);
    assert_eq!(
        json!({"names":["methods","read_output"],"pages":[[2,2,false,false],[1,1,true,false]]}),
        facts(&result).value
    );
}

#[tokio::test]
async fn output_readers_never_treat_partial_or_lossy_pages_as_complete() {
    for case in [
        "incomplete",
        "capture_truncated",
        "cleanup_incomplete",
        "offset",
        "gap",
        "short_raw",
        "end",
        "lossy",
        "missing_raw",
        "truncated",
    ] {
        let result = run(
            r#"
            const out = await tools.read_output({id:"capture"});
            const [text,json,line,record] = await Promise.allSettled([
                out.text(),out.json(),out.lines().next(),out.line_records("stdout").next(),
            ]);
            const row = record.value?.value;
            return {
                rejected:[text,json,line].every(r => r.status === "rejected"),
                diagnostic:record.status,
                flags:row && [row.complete,row.capture_truncated,row.cleanup_incomplete],
                raw:row && Array.from((await out.chunks().next()).value.segments[0].raw_bytes ?? []),
            };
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
                        "short_raw" => fields["segments"][0]["raw_bytes"] = json!([49]),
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
        let recorded = facts(&result);
        assert_eq!(true, recorded.value["rejected"], "{case}");
        match case {
            "gap" | "short_raw" => assert_eq!("rejected", recorded.value["diagnostic"], "{case}"),
            "incomplete" | "capture_truncated" | "cleanup_incomplete" => {
                assert_eq!(json!([49, 32]), recorded.value["raw"], "{case}");
                assert_eq!(
                    json!([
                        case != "incomplete",
                        case == "capture_truncated",
                        case == "cleanup_incomplete"
                    ]),
                    recorded.value["flags"],
                    "{case}"
                );
            }
            _ => {}
        }
        assert_eq!(1, recorded.actions.len());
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
            return [lines,await file.text(),file.size_bytes,"raw_text" in file,"content_hash" in file];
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
                json!([["中", "", "last"], "中\r\n\nlast", 10, false, false]),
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
