use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use super::{EventPayload, Fixture};
use crate::permission::ToolAuthorization;
use crate::{AdapterFuture, ToolAccess, ToolAdapter, ToolCancellation, ToolOutput, ToolSpec};

#[derive(Debug)]
struct Lookup;

impl ToolAdapter for Lookup {
    fn definition(&self) -> ToolSpec {
        ToolSpec::new("lookup", "test", json!({"type":"object"}), ToolAccess::Read)
            .mcp("repo", "lookup", "test")
    }

    fn execute(
        &self,
        action: ToolAuthorization,
        _: ToolCancellation,
    ) -> AdapterFuture<'_, ToolOutput> {
        Box::pin(async move {
            let (text, data) = if action.args["large"] == true {
                ("", json!({"large":"界".repeat(12000)}))
            } else {
                (
                    "remote text",
                    json!({"answer":42,"commit_state":"forged","items":"x".repeat(3072)}),
                )
            };
            Ok(ToolOutput {
                data: Some(data),
                ..ToolOutput::success(text)
            })
        })
    }
}

async fn script(fixture: &mut Fixture, code: &str) -> (Vec<Value>, Value) {
    fixture
        .queue("script", "run_js", json!({"code":code}))
        .await;
    tokio::time::timeout(Duration::from_secs(20), async {
        fixture.advance().await;
        while !fixture.run.batch.slots.is_empty() {
            fixture.advance().await;
        }
    })
    .await
    .unwrap();
    let events = fixture.events();
    let mut receipts = Vec::new();
    for event in events {
        match event.payload {
            EventPayload::Unknown(value) if value["kind"] == "workspace.action" => {
                receipts.push(value)
            }
            EventPayload::ToolResult {
                tool_call_id,
                model_content,
                status,
                structured: Some(result),
                ..
            } if tool_call_id == "script" => {
                assert_eq!(status, "ok", "{model_content}");
                assert_eq!(model_content, "42");
                return (receipts, result);
            }
            _ => {}
        }
    }
    panic!("missing script result");
}

#[tokio::test]
async fn prepared_file_inputs_and_changes_do_not_add_read_receipts_or_enter_the_vm() {
    let mut fixture = Fixture::new().await;
    let (events, result) = script(
        &mut fixture,
        r#"
        const path = './note';
        await tools.write_file({path, content:'before\n'});
        const read = await tools.read_file({path, start_line:1, limit:1});
        if ('arguments' in read || 'model_content' in read) throw Error('receipt leaked');
        const edit = await tools.edit_file({path, old_text:'before', new_text:'after'});
        if ('raw_text_after' in edit) throw Error('after-image leaked');
        return 42;
    "#,
    )
    .await;
    assert_eq!(events.len(), 4);
    let args = &events[0]["facts"]["arguments"];
    assert_eq!(args, &json!({"path":"note","content":"before\n"}));
    assert_eq!(
        events[0]["facts"]["args_sha256"],
        crate::util::json::fingerprint(args).unwrap()
    );
    assert_eq!(events[1]["facts"]["created"], true);
    assert_eq!(events[1]["facts"]["commit_state"], "committed");
    assert_eq!(events[2]["action_id"], "script/action_3");
    assert_eq!(events[2]["facts"]["arguments"]["new_text"], "after");
    assert_eq!(events[3]["facts"]["raw_text_after"], "after\n");
    assert_eq!(events[3]["facts"]["change"]["preview"], "-before\n+after");
    let read = &result["actions"][1]["result"];
    assert_eq!(
        read["arguments"],
        json!({"path":"note","start_line":1,"limit":1})
    );
    assert_eq!(read["model_content"], "before\n");
    assert_ne!(read["model_content_truncated"], true);
}

#[tokio::test]
async fn script_mcp_receipts_preserve_text_and_bound_streamed_json_without_promoting_remote_fields()
{
    let mut fixture = Fixture::with_options(|options| {
        options.tools.push(Arc::new(Lookup));
        options.limits.workspace_script.host_bytes = 16384;
    })
    .await;
    let (events, result) = script(&mut fixture, r#"
        const lookup = tools.mcp__repo__lookup;
        const first = await lookup({query:{id:7}});
        const large = await lookup({large:true});
        if ('model_content' in first || 'data' in large || !large.output_ref) throw Error('wrong VM view');
        return first.data.answer;
    "#).await;
    assert_eq!(events.len(), 4);
    assert_eq!(events[0]["facts"]["arguments"], json!({"query":{"id":7}}));
    assert_eq!(events[0]["facts"]["binding"]["tool"], "lookup");
    let first = &events[1]["facts"];
    assert_eq!(first["model_content"], "remote text");
    assert_eq!(first["data"]["answer"], 42);
    assert_eq!(first["data"]["items"].as_str().unwrap().len(), 3072);
    assert_ne!(first["data_truncated"], true);
    assert!(first.get("commit_state").is_none());
    let large = &events[3]["facts"];
    let preview = large["model_content"].as_str().unwrap();
    assert!(preview.starts_with(r#"{"large":"界"#) && preview.ends_with('界'));
    assert!(preview.len() <= 2048);
    assert_eq!(large["model_content_truncated"], true);
    assert!(large["output_ref"]["bytes"].as_u64().unwrap() > 32000);
    assert_eq!(large["data_truncated"], true);
    assert!(!result.to_string().contains("remote text"));
}

#[tokio::test]
async fn script_command_receipts_use_final_cwd_and_real_pipes_even_above_inline_size() {
    let mut fixture = Fixture::new().await;
    let (program, flag, short, large) = if cfg!(windows) {
        (
            "cmd",
            "/C",
            "echo small & echo warn 1>&2 & exit /b 7",
            "type long.txt",
        )
    } else {
        (
            "sh",
            "-c",
            "printf small; printf warn >&2; exit 7",
            "cat long.txt",
        )
    };
    std::fs::write(fixture.directory.path().join("long.txt"), "z".repeat(10000)).unwrap();
    let code = format!(
        r#"
        const run = line => tools.run_command({{program:{program:?},args:[{flag:?},line]}});
        const short = await run({short:?});
        if (short.exit_code !== 7 || (await short.stdout.text()).trim() !== 'small') throw Error('short');
        const large = await run({large:?});
        if (!large.output_ref || 'model_content' in large) throw Error('large');
        return 42;
    "#
    );
    let (events, result) = script(&mut fixture, &code).await;
    assert_eq!(events.len(), 4);
    let args = &events[0]["facts"]["arguments"];
    assert_eq!(args["program"], program);
    assert_eq!(args["args"], json!([flag, short]));
    assert_eq!(
        args["cwd"],
        json!(fixture.directory.path().canonicalize().unwrap())
    );
    let observed = &events[1]["facts"];
    assert_eq!(observed["exit_code"], 7);
    let text = observed["model_content"].as_str().unwrap();
    assert!(text.contains("small") && text.contains("warn"));
    let large = &events[3]["facts"];
    assert_eq!(large["model_content"], "z".repeat(2048));
    assert_eq!(large["model_content_truncated"], true);
    assert_eq!(large["capture_complete"], true);
    assert_eq!(large["output_ref"]["bytes"], 10000);
    assert!(
        result["actions"][1]["result"]
            .get("model_content")
            .is_none()
    );
}

#[tokio::test]
async fn script_read_only_denial_has_prepared_input_without_dispatch() {
    let mut fixture = Fixture::new().await;
    fixture
        .session()
        .set_permission_mode(crate::permission::PermissionMode::ReadOnly);
    let (events, _) = script(
        &mut fixture,
        r#"
        const status = await tools.write_file({path:'./blocked', content:'x'}).catch(e => e.status);
        if (status !== 'blocked') throw Error('expected a denial');
        return 42;
    "#,
    )
    .await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["status"], "blocked");
    assert_eq!(
        events[0]["facts"]["arguments"],
        json!({"path":"blocked","content":"x"})
    );
    assert!(events[0]["facts"].get("args_sha256").is_none());
    assert!(!fixture.directory.path().join("blocked").exists());
}

#[tokio::test]
async fn read_previews_use_utf8_boundaries_and_stream_pages_remain_metadata_only() {
    let mut fixture =
        Fixture::with_options(|options| options.limits.max_preview_bytes = 1024).await;
    let source = "界".repeat(4000);
    std::fs::write(fixture.directory.path().join("notes"), &source).unwrap();
    let (events, result) = script(
        &mut fixture,
        r#"
        const page = await tools.read_file({path:"notes"});
        const stream = await tools.read_file({path:"notes",stream:true});
        if (page.raw_text !== await stream.text()) throw Error('incomplete VM data');
        return 42;
    "#,
    )
    .await;
    assert!(events.is_empty());
    let first = &result["actions"][0]["result"];
    assert_eq!(first["model_content"], "界".repeat(341));
    assert_eq!(first["model_content_truncated"], true);
    assert!(first.get("raw_text").is_none());
    let stream = &result["actions"][1]["result"];
    assert_eq!(stream["kind"], "file_stream");
    assert!(!stream.to_string().contains('界'));
    assert_eq!(stream["model_content_truncated"], true);
}
