//! Shared presentation for journal calls, script actions and approval requests.

use serde_json::{Value, json};

pub(crate) fn describe(tool: &str, args: &Value) -> Value {
    // Keep the MCP argument object intact even when it has its own command,
    // server or tool fields. T3 uses this envelope for nested proxies too.
    let (tool, args) = kuku::tool_action(tool, args);
    if let Some((server, remote)) = mcp_name(tool) {
        return json!({
            "name": tool, "title": format!("MCP {server}.{remote}"), "kind": "other",
            "rawInput": {"server":server, "tool":remote, "arguments":args},
            "_meta": {"is_mcp_tool_call":true},
        });
    }

    let mut input = args.clone();
    if tool == "run_command"
        && args.get("command").is_none()
        && let Some(command) = command_line(args, cfg!(windows))
    {
        input["command"] = command.into();
        if let Some(title) = args["title"].as_str()
            && args.get("description").is_none()
        {
            input["description"] = title.into();
        }
    }
    // These searches have no file location. T3 uses query as the result
    // label and otherwise drops the preview when it cannot find a path.
    let session_query = if tool == "query_session" {
        if let Some(phrases) = args["search"].as_array() {
            Value::String(
                phrases
                    .iter()
                    .take(8)
                    .filter_map(Value::as_str)
                    .map(|p| &p[..p.floor_char_boundary(160)])
                    .collect::<Vec<_>>()
                    .join(" · "),
            )
        } else if let Some(id) = args["event_id"].as_u64() {
            Value::String(format!("#{id}"))
        } else {
            args["search"].clone()
        }
    } else {
        Value::Null
    };
    let query = match tool {
        "search_output" => &args["text"],
        "query_session" => &session_query,
        "tool_search" if args["names"].is_array() => &args["names"][0],
        "tool_search" => &args["source"],
        _ => &Value::Null,
    };
    if query.is_string() && input.get("query").is_none() {
        input["query"] = query.clone();
    }
    let get = |key: &str| input[key].as_str().unwrap_or_default();
    let (kind, label, subject, detail) = match tool {
        "read_file" => ("read", "Read", get("path"), ""),
        "stat_file" => ("read", "Inspect", get("path"), ""),
        "view_image" => ("read", "View image", get("path"), ""),
        "edit_file" => ("edit", "Edit", get("path"), get("brief")),
        "write_file" => ("edit", "Write", get("path"), get("brief")),
        "remove_file" => ("delete", "Delete", get("path"), get("brief")),
        "find_files" => ("search", "Find files", get("pattern"), get("path")),
        "search_text" => ("search", "Search text", get("pattern"), get("path")),
        "run_command" => ("execute", "Run", get("command"), get("title")),
        "run_js" => ("other", "Run JavaScript", get("title"), ""),
        "fetch_url" => ("fetch", "Fetch", get("url"), ""),
        "read_output" => ("read", "Read output", get("id"), get("name")),
        "search_output" => (
            "search",
            "Search output",
            get("text"),
            args["id"].as_str().unwrap_or(get("name")),
        ),
        "tool_search" => ("search", "Find tools", get("query"), ""),
        "call_tool" => ("other", "Call", get("name"), ""),
        "query_session" => (
            "search",
            "Search session",
            get("query"),
            args["view"].as_str().unwrap_or(get("kind")),
        ),
        "search_skills" => ("search", "Search skills", get("query"), ""),
        "use_skill" => ("other", "Use skill", get("skill_name"), ""),
        "ask_user" => ("other", "Ask", get("question"), ""),
        "delegate" => (
            "other",
            "Delegate",
            args["to"].as_str().unwrap_or(get("name")),
            get("task"),
        ),
        "send_message" => ("other", "Message", get("to"), get("message")),
        "wait_job" => ("other", "Wait for job", get("job_id"), ""),
        "cancel_job" => ("other", "Cancel job", get("job_id"), ""),
        "save_value" => ("other", "Save value", get("name"), get("output_id")),
        "list_values" => ("other", "List values", get("prefix"), ""),
        "update_memory" => ("other", "Update memory", get("scope"), get("heading")),
        "create_output" => ("other", "Create output", "", ""),
        "append_output" => ("other", "Append to output", get("id"), ""),
        "finish_output" => ("other", "Finish output", get("id"), ""),
        "list_agents" => ("other", "List agents", "", ""),
        "list_models" => ("other", "List models", "", ""),
        "list_jobs" => ("other", "List jobs", "", ""),
        "list_skills" => ("other", "List skills", "", ""),
        _ => ("other", tool, "", ""),
    };
    let mut title = label.to_owned();
    let mut separator = " ";
    for part in [subject, detail].into_iter().filter(|s| !s.is_empty()) {
        title.push_str(separator);
        separator = " · ";
        let end = part.floor_char_boundary(part.len().min(256));
        title.push_str(&part[..end].replace(['\r', '\n'], " "));
        if end < part.len() {
            title.push('…');
        }
    }
    // Some clients reserve the bare tool_search name for their own MCP catalog.
    let name = if tool == "tool_search" {
        "kuku.tool_search"
    } else {
        tool
    };
    let mut call = json!({"name":name, "kind":kind});
    call["title"] = title.into();
    call["rawInput"] = input;
    call
}

fn mcp_name(name: &str) -> Option<(&str, &str)> {
    let (server, remote) = name.strip_prefix("mcp__")?.split_once("__")?;
    (kuku::McpBinding::valid_server(server)
        && (1..=128).contains(&remote.len())
        && remote
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
    .then_some((server, remote))
}

// Display only. The native invocation has no implicit shell. A string keeps
// clients from trimming or dropping array entries, including empty arguments.
pub(crate) fn command_line(args: &Value, windows: bool) -> Option<String> {
    let program = args["program"].as_str().filter(|s| !s.trim().is_empty())?;
    let argv = match args.get("args") {
        None => &[][..],
        Some(values) => values.as_array()?.as_slice(),
    };
    let mut line = String::new();
    for word in std::iter::once(Some(program)).chain(argv.iter().map(Value::as_str)) {
        let word = word?;
        if !line.is_empty() {
            line.push(' ');
        }
        if !word.is_empty()
            && word
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b))
        {
            line.push_str(word);
        } else if windows {
            // Windows argv parsing doubles backslashes only before quotes,
            // including the closing quote of a path ending in a separator.
            line.push('"');
            let mut slashes = 0;
            for ch in word.chars() {
                if ch == '"' {
                    line.extend(std::iter::repeat_n('\\', slashes + 1));
                }
                line.push(ch);
                slashes = if ch == '\\' { slashes + 1 } else { 0 };
            }
            line.extend(std::iter::repeat_n('\\', slashes));
            line.push('"');
        } else {
            line.push('\'');
            for ch in word.chars() {
                if ch == '\'' {
                    line.push_str("'\\''");
                } else {
                    line.push(ch);
                }
            }
            line.push('\'');
        }
    }
    Some(line)
}

pub(super) fn result(
    tool: &str,
    status: &str,
    summary: &str,
    model_content: &str,
    structured: Option<&Value>,
    truncated: bool,
) -> Value {
    let facts = structured.unwrap_or(&Value::Null);
    let command = tool == "run_command" || (tool.is_empty() && facts["kind"] == "command_result");
    let preview = facts["output_preview"]
        .as_str()
        .filter(|s| !s.is_empty() && command);
    let text = if model_content.is_empty() {
        preview.unwrap_or(summary)
    } else {
        model_content
    };
    let mut update = json!({
        "rawOutput": {"status":status, "summary":summary, "truncated":truncated},
        "content": [{"type":"content", "content":{"type":"text", "text":text}}],
    });
    let raw = &mut update["rawOutput"];
    if let Some(facts) = structured {
        raw["structured"] = facts.clone();
    }
    if mcp_name(tool).is_some()
        || (matches!(tool, "" | "call_tool") && facts["binding"].is_object())
    {
        raw["result"] = json!({"content":[{"type":"text", "text":text}], "isError":status != "ok"});
        if facts["data"].is_object() {
            raw["result"]["structuredContent"] = facts["data"].clone();
        }
        if status != "ok" {
            raw["error"] = json!({"message": text});
        }
    } else if command {
        // A successfully observed exit may be nonzero. Jobs, failed starts
        // and signal exits need not have an exit code at all.
        if let Some(code) = facts["exit_code"].as_i64() {
            raw["exitCode"] = code.into();
        }
        raw["output"] = if status == "ok" && !facts["signal"].is_number() {
            preview.unwrap_or(text).into()
        } else {
            // T3 reads rawOutput before ACP content. Include the failure
            // reason as well as any output produced before interruption.
            let mut output = String::new();
            if !summary.is_empty() && !text.contains(summary) {
                output.push_str(summary);
                output.push('\n');
            }
            output.push_str(text);
            if let Some(extra) = preview.filter(|output| !text.contains(output)) {
                output.push('\n');
                output.push_str(extra);
            }
            output.into()
        };
    } else {
        raw["output"] = text.into();
    }
    update
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_lookup_labels_keep_terms_and_exact_reads() {
        let args = json!({"search":["a","b"],"view":"user"});
        let info = describe("query_session", &args);
        assert_eq!(info["rawInput"]["search"], args["search"]);
        assert_eq!(info["rawInput"]["query"], "a · b");
        assert_eq!(info["title"], "Search session a · b · user");
        assert_eq!(
            describe("query_session", &json!({"event_id":19}))["title"],
            "Search session #19"
        );
    }

    #[test]
    fn native_arguments_are_literal_on_both_platforms() {
        let args = json!({
            "program":"my tool", "args":["a", "", "two words", "it's", "\"", "$HOME", "雪"],
            "cwd":"work", "title":"Inspect the argument list"
        });
        assert_eq!(
            command_line(&args, false).unwrap(),
            r#"'my tool' a '' 'two words' 'it'\''s' '"' '$HOME' '雪'"#
        );
        assert_eq!(
            command_line(&args, true).unwrap(),
            r#""my tool" a "" "two words" "it's" "\"" "$HOME" "雪""#
        );
        let win = json!({"program":r"C:\Program Files\tool.exe", "args":[r"C:\x y\",r#"a\"b"#]});
        assert_eq!(
            command_line(&win, true).unwrap(),
            r#""C:\Program Files\tool.exe" "C:\x y\\" "a\\\"b""#
        );
        let call = describe("run_command", &args);
        let input = &call["rawInput"];
        for key in ["program", "args", "cwd", "title"] {
            assert_eq!(input[key], args[key]);
        }
        assert_eq!(input["description"], args["title"]);
        assert_eq!(
            input["command"],
            command_line(&args, cfg!(windows)).unwrap()
        );
        assert_eq!(
            describe("run_command", &json!({"program":"pwd"}))["rawInput"]["command"],
            "pwd"
        );
        let invalid = json!({"program":"test", "args":["x", null]});
        assert_eq!(describe("run_command", &invalid)["rawInput"], invalid);
    }

    #[test]
    fn titles_are_short_but_inputs_and_facts_are_verbatim() {
        let args = json!({"title":"检查数据", "code":"return 'token=example'"});
        let call = describe("run_js", &args);
        assert_eq!(call["kind"], "other");
        assert!(call["title"].as_str().unwrap().contains("检查数据"));
        assert_eq!(call["rawInput"], args);
        let args = json!({"path":"长".repeat(1000), "brief":"save", "content":"password=example"});
        let call = describe("write_file", &args);
        assert_eq!(call["kind"], "edit");
        assert!(call["title"].as_str().unwrap().len() < 300);
        assert_eq!(call["rawInput"], args);
        let update = result(
            "read_file",
            "ok",
            "read",
            "password=example",
            Some(&args),
            true,
        );
        assert_eq!(update["rawOutput"]["structured"], args);
        assert_eq!(update["rawOutput"]["truncated"], true);
        assert_eq!(
            update["content"][0],
            json!({"type":"content","content":{"type":"text","text":"password=example"}})
        );
        assert!(update.get("status").is_none());
    }

    #[test]
    fn command_output_distinguishes_process_exit_from_tool_failure() {
        let facts =
            json!({"kind":"command_result","exit_code":7,"output_preview":"stderr:\nproblem\n"});
        let update = result(
            "run_command",
            "ok",
            "command exited 7",
            "model view",
            Some(&facts),
            false,
        );
        assert_eq!(update["rawOutput"]["exitCode"], 7);
        assert_eq!(update["rawOutput"]["output"], facts["output_preview"]);
        assert_eq!(update["content"][0]["content"]["text"], "model view");
        let stopped =
            json!({"termination":"timed_out","exit_code":null,"output_preview":"started"});
        let update = result(
            "run_command",
            "error",
            "timed out",
            "cleanup pending",
            Some(&stopped),
            true,
        );
        assert_eq!(
            update["rawOutput"]["output"],
            "timed out\ncleanup pending\nstarted"
        );
        assert!(update["rawOutput"].get("exitCode").is_none());
        let denied = result("run_command", "blocked", "denied", "", None, false);
        assert_eq!(denied["rawOutput"]["output"], "denied");
        assert!(denied["rawOutput"].get("exitCode").is_none());
        let script = result("run_js", "ok", "finished", "reply", Some(&facts), false);
        assert!(script["rawOutput"].get("exitCode").is_none());
    }

    #[test]
    fn sdk_mcp_names_and_wrapped_calls_share_one_t3_identity() {
        let spec = kuku::ToolSpec::new("echo", "", json!({}), kuku::ToolAccess::Execute).mcp(
            "t3_code",
            "Second.echo__v2",
            "scope",
        );
        assert_eq!(spec.name, "mcp__t3_code__Second.echo__v2");
        let args = json!({"command":"opaque", "name":"nested", "arguments":{"value":1}});
        let direct = describe(&spec.name, &args);
        let wrapped = describe("call_tool", &json!({"name":spec.name, "arguments":args}));
        assert_eq!(direct, wrapped);
        assert_eq!(direct["title"], "MCP t3_code.Second.echo__v2");
        assert_eq!(direct["_meta"]["is_mcp_tool_call"], true);
        assert_eq!(
            direct["rawInput"],
            json!({"server":"t3_code","tool":"Second.echo__v2","arguments":args})
        );
        let facts = json!({"kind":"host_tool_result", "binding":spec.binding, "data":{"value":7}});
        let update = result(
            "call_tool",
            "error",
            "failed",
            "diagnostic",
            Some(&facts),
            false,
        );
        let raw = &update["rawOutput"];
        assert_eq!(raw["structured"], facts);
        assert_eq!(raw["result"]["structuredContent"], facts["data"]);
        assert_eq!(raw["result"]["isError"], true);
        assert_eq!(raw["error"]["message"], "diagnostic");
    }
}
