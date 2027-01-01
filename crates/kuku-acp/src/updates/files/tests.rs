use super::*;

fn cwd() -> &'static Path {
    Path::new(if cfg!(windows) { r"C:\work" } else { "/work" })
}

fn result(tool: &str, args: &Value, facts: &Value) -> Value {
    let mut update = json!({"status":"completed", "content":[{"type":"content","content":{"type":"text","text":"receipt"}}]});
    annotate(&mut update, tool, args, Some(facts), cwd());
    update
}

fn version(text: &str) -> String {
    format!("sha256:{}", config_sha256(text.as_bytes()))
}

#[test]
fn only_file_tools_use_paths_and_recorded_targets_take_precedence() {
    let args = json!({"path":"./link", "start_line":7});
    let mut pending = json!({});
    annotate(&mut pending, "read_file", &args, None, cwd());
    assert_eq!(
        pending["locations"],
        json!([{"path":cwd().join("link"), "line":7}])
    );
    let facts = json!({"canonical_path":cwd().join("target"),"start_line":8});
    assert_eq!(
        result("read_file", &args, &facts)["locations"],
        json!([{"path":cwd().join("target"), "line":8}])
    );
    for tool in ["stat_file", "view_image", "remove_file"] {
        let update = result(tool, &args, &facts);
        assert_eq!(update["locations"], json!([{"path":cwd().join("target")}]));
        assert_eq!(update["content"].as_array().unwrap().len(), 1);
    }
    for tool in ["read_output", "run_js", "mcp__srv__read_file"] {
        assert!(result(tool, &args, &facts).get("locations").is_none());
    }
}

#[test]
fn search_uses_bounded_match_locations_without_context_or_double_prefixes() {
    let args = json!({"path":"src"});
    let file = cwd().join("src").join("a.rs");
    let facts = json!({"kind":"search_results", "matches":[
        {"path":"src/a.rs","line_number":4}, {"path":file,"line_number":7},
        {"path":"b","match_count":3}, {"path":"c","line_number":4294967296_u64}
    ],"context_lines":[{"path":"src/a.rs","line_number":3}]});
    assert_eq!(
        result("search_text", &args, &facts)["locations"],
        json!([
            {"path":file,"line":4}, {"path":file,"line":7},
            {"path":cwd().join("b")}, {"path":cwd().join("c")}
        ])
    );
    let mut files = json!({"kind":"file_list","paths":[]});
    assert_eq!(
        result("find_files", &args, &files)["locations"],
        json!([{"path":cwd().join("src")}])
    );
    files["paths"] = json!(
        (0..MAX_LOCATIONS + 1)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        result("find_files", &args, &files)["locations"]
            .as_array()
            .unwrap()
            .len(),
        MAX_LOCATIONS
    );
}

#[test]
fn creation_requires_a_confirmed_complete_write_and_preserves_text() {
    let args = json!({"path":"file", "content":"新\n"});
    let mut facts = json!({"mutation":"file_write", "commit_state":"committed",
        "created":true,"content_hash_before":null, "content_hash_after":version("新\n"), "bytes_written":4});
    let update = result("write_file", &args, &facts);
    assert_eq!(update["content"][0]["content"]["text"], "receipt");
    assert_eq!(
        update["content"][1],
        json!({"type":"diff","path":cwd().join("file"),"newText":"新\n"})
    );
    let mut failed = json!({"status":"failed"});
    annotate(&mut failed, "write_file", &args, Some(&facts), cwd());
    assert!(failed.get("content").is_none());
    facts["commit_state"] = "published_unconfirmed".into();
    assert!(result("write_file", &args, &facts)["content"][1].is_null());
    facts["commit_state"] = "committed".into();
    facts["raw_text_after"] = "新".into();
    facts["raw_text_after_truncated"] = true.into();
    let script = json!({"path":"file"});
    assert!(result("write_file", &script, &facts)["content"][1].is_null());
    assert_eq!(
        result("write_file", &args, &facts)["content"][1]["newText"],
        "新\n"
    );
}

#[test]
fn empty_existing_files_are_not_creations_and_limits_do_not_clip_diffs() {
    let args = json!({"path":"file", "content":"new"});
    let mut facts = json!({"kind":"file_write", "commit_state":"committed", "created":false,
        "content_hash_before":version(""), "content_hash_after":version("new"), "bytes_written":3,
        "change":{"preview":"+new","preview_line_numbers":[1],"preview_truncated":false}});
    assert_eq!(
        result("write_file", &args, &facts)["content"][1]["oldText"],
        ""
    );
    let large = "x".repeat(MAX_TEXT_BYTES + 1);
    facts["content_hash_after"] = version(&large).into();
    facts["bytes_written"] = large.len().into();
    facts["raw_text_after"] = large.into();
    assert!(result("write_file", &args, &facts)["content"][1].is_null());
}

#[test]
fn disjoint_changes_restore_only_full_hash_verified_text() {
    let old = "top\r\nold\r\nkept\r\nend";
    let new = "top\r\nnew\r\nextra\r\nkept\r\n";
    let args = json!({"old_text":"old","new_text":"new"});
    let mut facts = json!({"kind":"file_edit","path":"file","commit_state":"committed",
        "content_hash_before":version(old),"content_hash_after":version(new),
        "bytes_written":new.len(),"raw_text_after":new,
        "change":{"preview":"-old\n+new\n+extra\n-end","preview_line_numbers":[2,2,3,4],"preview_truncated":false}});
    let update = result("edit_file", &args, &facts);
    assert_eq!(update["locations"][0]["line"], 2);
    assert_eq!(
        update["content"][1],
        json!({"type":"diff","path":cwd().join("file"),"oldText":old,"newText":new})
    );
    facts["content_hash_before"] = version("different").into();
    assert!(result("edit_file", &args, &facts)["content"][1].is_null());
    facts["change"] = json!({"first_changed_line":41});
    let update = result("edit_file", &args, &facts);
    assert_eq!(update["locations"][0]["line"], 41);
    assert!(update["content"][1].is_null());
}
