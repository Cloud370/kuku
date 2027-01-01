//! File locations and whole-file ACP v1 diffs from recorded tool evidence only.

use std::path::{Path, PathBuf};

use kuku::config::config_sha256;
use serde_json::{Value, json};

// Repeating an absolute workspace prefix can dwarf the original search page.
const MAX_LOCATIONS: usize = 256;
const MAX_PATH_BYTES: usize = 128 * 1024;
const MAX_TEXT_BYTES: usize = 256 * 1024;

pub(super) fn annotate(
    update: &mut Value,
    tool: &str,
    args: &Value,
    structured: Option<&Value>,
    cwd: &Path,
) {
    let facts = structured.unwrap_or(&Value::Null);
    let line = match tool {
        "read_file" => facts["start_line"]
            .as_u64()
            .or_else(|| args["start_line"].as_u64()),
        "stat_file" | "view_image" | "remove_file" => None,
        "write_file" | "edit_file" => {
            let change = &facts["change"];
            change["first_changed_line"]
                .as_u64()
                .or_else(|| change["preview_line_numbers"][0].as_u64())
        }
        "find_files" | "search_text" => {
            let hits = search_locations(cwd, tool, facts);
            if !hits.is_empty() {
                update["locations"] = Value::Array(hits);
                return;
            }
            None
        }
        _ => return,
    };
    let target = facts["canonical_path"]
        .as_str()
        .or_else(|| facts["path"].as_str())
        .or_else(|| args["path"].as_str())
        .or_else(|| matches!(tool, "find_files" | "search_text").then_some("."));
    let Some(path) = target.and_then(|p| absolute(cwd, p)) else {
        return;
    };
    if update["status"] == "completed"
        && let Some(diff) = committed_diff(tool, args, facts, &path)
    {
        if update["content"].is_null() {
            update["content"] = Value::Array(Vec::new());
        }
        if let Some(content) = update["content"].as_array_mut() {
            content.push(diff);
        }
    }
    update["locations"] = Value::Array(vec![location(path, line)]);
}

fn absolute(cwd: &Path, path: &str) -> Option<String> {
    if path.is_empty()
        || path.len() > MAX_PATH_BYTES
        || cwd.as_os_str().len() > MAX_PATH_BYTES
        || path.contains('\0')
    {
        return None;
    }
    // Keep '..' in unprepared arguments. Only the tool can resolve symlinks.
    let path: PathBuf = cwd.join(path).components().collect();
    if !path.is_absolute() || path.as_os_str().len() > MAX_PATH_BYTES {
        return None;
    }
    path.into_os_string().into_string().ok()
}

fn location(path: String, line: Option<u64>) -> Value {
    let mut item = json!({});
    item["path"] = path.into();
    if let Some(n @ 1..) = line.and_then(|n| u32::try_from(n).ok()) {
        item["line"] = n.into();
    }
    item
}

fn search_locations(cwd: &Path, tool: &str, facts: &Value) -> Vec<Value> {
    let rows = match (tool, facts["kind"].as_str()) {
        ("find_files", Some("file_list")) => &facts["paths"],
        ("search_text", Some("search_results")) => &facts["matches"],
        _ => return Vec::new(),
    };
    let mut remaining = MAX_PATH_BYTES;
    let mut locations = Vec::new();
    for row in rows.as_array().into_iter().flatten().take(MAX_LOCATIONS) {
        // Paths are workspace-relative even for searches rooted in a subdirectory.
        let name = if tool == "find_files" {
            row.as_str()
        } else {
            row["path"].as_str()
        };
        let Some(path) = name.and_then(|p| absolute(cwd, p)) else {
            continue;
        };
        if path.len() > remaining {
            break;
        }
        remaining -= path.len();
        locations.push(location(path, row["line_number"].as_u64()));
    }
    locations
}

fn verified(text: &str, version: &Value) -> bool {
    text.len() <= MAX_TEXT_BYTES
        && version
            .as_str()
            .and_then(|v| v.strip_prefix("sha256:"))
            .is_some_and(|hash| hash == config_sha256(text.as_bytes()))
}

fn committed_diff(tool: &str, args: &Value, facts: &Value, path: &str) -> Option<Value> {
    // Script action receipts use mutation. Direct results and script summaries use kind.
    let kind = facts["kind"]
        .as_str()
        .or_else(|| facts["mutation"].as_str());
    let input = match (tool, kind) {
        ("write_file", Some("file_write")) => &args["content"],
        ("edit_file", Some("file_edit")) => &args["new_text"],
        _ => return None,
    };
    if facts["commit_state"] != "committed" {
        return None;
    }
    let before = facts.get("content_hash_before")?;
    let after = &facts["content_hash_after"];
    if before == after {
        return None;
    }
    let new = facts["raw_text_after"]
        .as_str()
        .filter(|_| facts["raw_text_after_truncated"] != true)
        .or_else(|| input.as_str())?;
    if facts["bytes_written"].as_u64()? != new.len() as u64 || !verified(new, after) {
        return None;
    }
    if before.is_null() {
        return (tool == "write_file" && facts["created"] != false)
            .then(|| json!({"type":"diff", "path":path, "newText":new}));
    }
    let old = if let Some(old) = args["old_text"]
        .as_str()
        .filter(|text| verified(text, before))
    {
        old.to_owned()
    } else {
        previous_text(new, &facts["change"], before)?
    };
    let mut diff = json!({"type":"diff", "path":path, "newText":new});
    diff["oldText"] = old.into();
    Some(diff)
}

// The preview records '-' positions in the old file and '+' positions in the
// new file. Undo the rows, carrying unchanged text verbatim. Removed rows lose
// their line endings, so only publish a candidate matching the recorded hash.
fn previous_text(new: &str, change: &Value, before: &Value) -> Option<String> {
    let preview = change["preview"].as_str()?;
    let numbers = change["preview_line_numbers"].as_array()?;
    if change["preview_truncated"] != false || preview.len() + new.len() > MAX_TEXT_BYTES {
        return None;
    }
    for ending in ["\n", "\r\n"] {
        let mut lines = new.split_inclusive('\n');
        let (mut i, mut j) = (1, 1);
        let mut old = String::with_capacity(new.len());
        for (row, n) in preview.split('\n').zip(numbers) {
            let removed = row.strip_prefix('-');
            let unchanged = n
                .as_u64()?
                .checked_sub(if removed.is_some() { i } else { j })?;
            for _ in 0..unchanged {
                old.push_str(lines.next()?);
            }
            i += unchanged;
            j += unchanged;
            if let Some(text) = removed {
                old.push_str(text);
                old.push_str(ending);
                i += 1;
            } else {
                row.strip_prefix('+')?;
                lines.next()?;
                j += 1;
            }
        }
        old.extend(lines);
        if verified(&old, before) {
            return Some(old);
        }
        if let Some(last) = old.strip_suffix(ending)
            && verified(last, before)
        {
            old.truncate(last.len());
            return Some(old);
        }
    }
    None
}

#[cfg(test)]
mod tests;
