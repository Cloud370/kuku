use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::execution::{
    CommandTermination, InstructionDirs, OutputReference, WorkspaceActionDetails,
};
use crate::tool::builtin::run_command::output::validate_output_id;

use super::directories::{ScriptDirectories, file_access};
use super::host::{bound_action_facts, bounded_json};
use super::{
    MAX_SCRIPT_ACTIONS, ScriptOperation, WorkspaceScriptActionFacts, WorkspaceScriptActionStatus,
    WorkspaceScriptFacts, WorkspaceScriptResultKind,
};

const MAX_RECOVERY_ROWS: usize = 4;
const MAX_RECOVERY_ROW_BYTES: usize = 1024;

impl WorkspaceScriptFacts {
    pub(crate) fn recovered(
        mut actions: Vec<WorkspaceScriptActionFacts>,
        workspace: Option<&Path>,
    ) -> crate::Result<(Self, InstructionDirs)> {
        if actions.len() > MAX_SCRIPT_ACTIONS {
            return Err(crate::Error::InvalidEventStream(
                "too many actions for one script".into(),
            ));
        }
        let cleanup_incomplete = actions
            .iter()
            .any(|action| action.result["cleanup_incomplete"] == true);
        // Receipts are in request order. Read-only actions have no durable
        // receipt, so never infer a read from a dispatched action or a path.
        let mut directories = ScriptDirectories::default();
        if let Some(workspace) = workspace {
            for (ordinal, action) in actions.iter().enumerate() {
                if action.status == WorkspaceScriptActionStatus::Ok
                    && let Some((directory, true)) =
                        file_access(&action.tool, &action.result, workspace, None)
                {
                    directories.insert(workspace, ordinal, directory, true);
                }
            }
        }
        bound_action_facts(&mut actions);
        let facts = Self {
            kind: WorkspaceScriptResultKind::WorkspaceScriptResult,
            value: Value::Null,
            output_ref: None,
            console_output_ref: None,
            console_capture_truncated: false,
            actions,
            timed_out: false,
            cleanup_incomplete,
            not_dispatched: 0,
        };
        Ok((facts, directories.snapshot()))
    }
}

pub(crate) fn append_recovery_evidence(
    content: &mut String,
    actions: &[WorkspaceScriptActionFacts],
    can_read_output: bool,
) {
    let recent = actions
        .iter()
        .rev()
        .filter_map(|action| recovery_row(&action.id, &action.tool, action.status, &action.result));
    let (rows, omitted) = select_rows(recent);
    if !rows.is_empty() {
        content.push_str("\nObserved host results (action IDs follow request order):");
        for row in &rows {
            content.push('\n');
            content.push_str(&row.to_string());
        }
    }
    if omitted != 0 {
        content.push_str(&format!(
            "\nAdditional observed results omitted: {omitted}."
        ));
    }
    if can_read_output && rows.iter().any(|row| row.get("output_ref").is_some()) {
        content.push_str(
            "\nInspect retained bytes with read_output({id, offset, limit}) using output_ref.",
        );
    }
}

/// Apply the same row and byte budgets when projecting recorded host actions.
/// Borrow each result in place. Never parse the script's return value or summary.
pub(crate) fn project_recovery_evidence(actions: &mut [Value]) -> Option<Vec<Value>> {
    let recent = actions.iter_mut().rev().filter_map(|action| {
        let tool = ScriptOperation::deserialize(action.get_mut("tool")?.take()).ok()?;
        recovery_row(
            action["id"].as_str()?,
            &tool,
            WorkspaceScriptActionStatus::deserialize(&action["status"]).ok()?,
            &action["result"],
        )
    });
    let (rows, _) = select_rows(recent);
    (!rows.is_empty()).then_some(rows)
}

fn select_rows(recent: impl Iterator<Item = Value>) -> (Vec<Value>, usize) {
    let mut rows = Vec::new();
    let mut remaining = MAX_RECOVERY_ROW_BYTES;
    let mut omitted = 0;
    for row in recent {
        if rows.len() == MAX_RECOVERY_ROWS {
            omitted += 1;
            continue;
        }
        match bounded_json(&row, remaining.saturating_sub(1)) {
            Ok(bytes) => {
                remaining -= bytes.len() + 1;
                rows.push(row);
            }
            Err(_) => omitted += 1,
        }
    }
    rows.reverse();
    (rows, omitted)
}

fn recovery_row(
    id: &str,
    tool: &ScriptOperation,
    status: WorkspaceScriptActionStatus,
    facts: &Value,
) -> Option<Value> {
    use ScriptOperation as Op;
    let ok = status == WorkspaceScriptActionStatus::Ok;
    let mut row = Value::Null;
    match tool {
        Op::External(_) => {
            row["status"] = json!(status);
            if let Some(reference) = output_reference(&facts["output_ref"]) {
                row["output_ref"] = json!(reference);
                row["capture_complete"] = facts["capture_complete"].clone();
            }
            if let Some(binding) = facts.get("binding").filter(|binding| binding.is_object()) {
                row["binding"] = binding.clone();
            }
            if facts["cleanup_incomplete"] == true {
                row["cleanup_incomplete"] = true.into();
            }
        }
        _ if status == WorkspaceScriptActionStatus::Unknown => {
            row["status"] = json!(status);
            for key in ["path", "name", "id"] {
                if let Some(target) = facts[key].as_str() {
                    row[key] = target.into();
                }
            }
        }
        Op::RunCommand => add_command(&mut row, facts)?,
        Op::WriteFile | Op::EditFile | Op::RemoveFile => {
            let details = WorkspaceActionDetails::deserialize(facts).ok()?;
            row["commit_state"] = json!(details.commit_state?);
            row["path"] = json!(facts["path"].as_str()?);
        }
        Op::FinishOutput if ok => {
            row["output_ref"] = json!(output_reference(&facts["output_ref"])?);
            row["capture_complete"] = facts["capture_complete"].clone();
        }
        Op::SaveValue if ok => {
            row["name"] = json!(facts["name"].as_str()?);
            row["output_ref"] = json!(output_reference(&facts["reference"])?);
        }
        Op::FinishOutput
        | Op::SaveValue
        | Op::FindFiles
        | Op::ReadFile
        | Op::SearchText
        | Op::StatFile
        | Op::ReadOutput
        | Op::SearchOutput
        | Op::ListValues
        | Op::ToolSearch
        | Op::CreateOutput
        | Op::AppendOutput => return None,
    }
    row["action"] = id.into();
    row["tool"] = json!(tool);
    Some(row)
}

/// Prefer the observed process outcome over generic diagnostics in a short Job
/// preview. Only the host action list can attest to execution inside a script.
pub(crate) fn command_failure_evidence(tool: &str, data: &Value, budget: usize) -> Option<String> {
    use WorkspaceScriptActionStatus::{Blocked, Error, Unknown};

    if tool == "run_command" && data["kind"] == "error" {
        return compact_failure(None, data, budget);
    }
    if tool != "run_js" || data["kind"] != "workspace_script_result" {
        return None;
    }
    let actions = data["actions"].as_array()?;
    let mut remaining = budget.min(MAX_RECOVERY_ROW_BYTES);
    let mut rows = Vec::new();
    // Reserve space for the most recent persistence failure. Every additional
    // receipt must fit in full, including its separator, in the same preview.
    for failure in [true, false] {
        if !failure && rows.is_empty() {
            return None;
        }
        for (index, action) in actions.iter().enumerate().rev() {
            if rows.len() == MAX_RECOVERY_ROWS || remaining <= 1 {
                break;
            }
            let facts = &action["result"];
            if action["tool"] != "run_command"
                || (facts["output_persistence_failed"] == true) != failure
                || facts["outcome_unknown"] == true
            {
                continue;
            }
            let (Some(id), Ok(status)) = (
                action["id"].as_str(),
                WorkspaceScriptActionStatus::deserialize(&action["status"]),
            ) else {
                continue;
            };
            if matches!(status, Blocked | Unknown) || (failure && status != Error) {
                continue;
            }
            let line = if rows.is_empty() {
                compact_failure(Some(id), facts, remaining)
            } else {
                recovery_row(id, &ScriptOperation::RunCommand, status, facts)
                    .and_then(|row| bounded_json(&row, remaining - 1).ok())
                    .and_then(|bytes| String::from_utf8(bytes).ok())
            };
            if let Some(line) = line {
                remaining -= line.len() + usize::from(!rows.is_empty());
                rows.push((index, line));
            }
        }
    }
    rows.sort_unstable_by_key(|(index, _)| *index);
    Some(
        rows.into_iter()
            .map(|(_, line)| line)
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

fn compact_failure(action: Option<&str>, facts: &Value, budget: usize) -> Option<String> {
    if facts["output_persistence_failed"] != true || facts["outcome_unknown"] == true {
        return None;
    }
    facts["started"].as_bool()?;
    let mut row = Value::Null;
    add_command(&mut row, facts)?;
    if let Some(id) = action {
        row["action"] = id.into();
        row["tool"] = "run_command".into();
    }
    // Keep each fact whole even when the escaped program label alone is too long.
    for field in ["program", "tool"] {
        if let Ok(bytes) = bounded_json(&row, budget) {
            return String::from_utf8(bytes).ok();
        }
        row.as_object_mut()?.remove(field);
    }
    if let Ok(bytes) = bounded_json(&row, budget) {
        return String::from_utf8(bytes).ok();
    }
    let mut line = action.unwrap_or_default().to_owned();
    let prefix = line.len();
    // An observed exit code or signal is more specific than the start flag.
    for field in ["exit_code", "signal", "started", "termination"] {
        if let Some(value) = row.get(field) {
            let separator = if line.is_empty() { "" } else { " " };
            let fact = format!("{separator}{field}={value}");
            if line.len() + fact.len() <= budget {
                line.push_str(&fact);
            }
        }
    }
    if line.len() == prefix {
        return None;
    }
    let failure = " output save failed";
    if line.len() + failure.len() <= budget {
        line.push_str(failure);
    }
    Some(line)
}

fn add_command(row: &mut Value, facts: &Value) -> Option<()> {
    let details = WorkspaceActionDetails::deserialize(facts).ok()?;
    if matches!(
        details.termination,
        Some(CommandTermination::TimedOut | CommandTermination::Cancelled) | None
    ) && details.started != Some(true)
    {
        return None;
    }
    if let Some(termination) = details.termination {
        row["termination"] = json!(termination);
    }
    if details.output_persistence_failed == Some(true) {
        row["output_persistence_failed"] = true.into();
    }
    if details.cleanup_incomplete == Some(true) {
        row["cleanup_incomplete"] = true.into();
    }
    if (details.termination.is_none() || details.output_persistence_failed == Some(true))
        && let Some(started) = details.started
    {
        row["started"] = started.into();
    }
    if let Some(program) = command_program(facts) {
        row["program"] = json!(program);
    }
    if matches!(
        details.termination,
        Some(CommandTermination::ProgramMissing | CommandTermination::StartFailed)
    ) {
        row["started"] = json!(false);
        return Some(());
    }
    if let Some(code) = details.exit_code {
        row["exit_code"] = json!(code);
    }
    if let Some(signal) = details.signal {
        row["signal"] = json!(signal);
    }
    if let Some(reference) = details
        .output_ref
        .filter(|reference| reference.bytes != 0 && validate_output_id(&reference.id).is_ok())
    {
        row["output_ref"] = json!(reference);
        if let Some(complete) = details.capture_complete {
            row["capture_complete"] = json!(complete);
        }
    }
    Some(())
}

pub(super) fn command_program(facts: &Value) -> Option<&str> {
    let program = facts["program"]
        .as_str()
        .or_else(|| facts["invocation"]["program"].as_str())?;
    Some(crate::execution::command_program_label(program)).filter(|program| !program.is_empty())
}

/// Keep the same bounded process observations in compact actions and durable receipts.
pub(crate) fn add_process_observations(facts: &mut Value, command: &Value) {
    if let Some(program) = command_program(command) {
        facts["program"] = program.into();
    }
    if let Some(started) = command["started"].as_bool() {
        facts["started"] = started.into();
    }
    if let Some(signal) = command["signal"]
        .as_i64()
        .and_then(|n| i32::try_from(n).ok())
    {
        facts["signal"] = signal.into();
    }
}

fn output_reference(value: &Value) -> Option<OutputReference> {
    let reference = OutputReference::deserialize(value).ok()?;
    validate_output_id(&reference.id).ok()?;
    Some(reference)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{MAX_RECOVERY_ROW_BYTES, WorkspaceScriptFacts, append_recovery_evidence};
    use crate::{
        WorkspaceScriptActionFacts, WorkspaceScriptActionStatus, WorkspaceScriptOperation,
    };

    #[test]
    fn recovered_instruction_dirs_only_include_confirmed_mutations_before_batch_shortening() {
        use WorkspaceScriptActionStatus::{Cancelled, Error, Ok, Unknown};
        use WorkspaceScriptOperation::{EditFile, External, ReadFile, RemoveFile, WriteFile};

        let root = std::env::temp_dir().join("workspace");
        let directory = "nested/".repeat(90) + "changed";
        let actions = [
            (ReadFile, Ok, "file_content", "read"),
            (WriteFile, Unknown, "file_write", "unsettled"),
            (WriteFile, Cancelled, "file_write", "cancelled"),
            (EditFile, Error, "file_edit", "error"),
            (External("remote".into()), Ok, "file_write", "external"),
            (EditFile, Ok, "file_edit", "changed"),
            (WriteFile, Ok, "file_write", "unconfirmed"),
            (RemoveFile, Ok, "file_remove", directory.as_str()),
        ]
        .into_iter()
        .enumerate()
        .map(|(n, (tool, status, kind, dir))| {
            let mut result = json!({
                "kind":kind, "canonical_path":root.join(dir).join("file"), "read_by":"executor",
                "commit_state":if dir == "unconfirmed" { "published_unconfirmed" } else { "committed" }
            });
            if dir == directory {
                result["padding"] = "x".repeat(700 * 1024).into();
            }
            WorkspaceScriptActionFacts {
                id: format!("action_{n}"),
                tool,
                status,
                summary: String::new(),
                truncated: false,
                result,
            }
        })
        .collect();
        let (recovered, directories) =
            WorkspaceScriptFacts::recovered(actions, Some(&root)).unwrap();
        let last = &recovered.actions.last().unwrap().result;
        assert_eq!(last["details_omitted"], true);
        assert!(last.get("canonical_path").is_none());
        assert_eq!(
            recovered.into_structured(directories).unwrap()["instruction_dirs"],
            json!({"workspace_hash":crate::execution::InstructionDirs::workspace_hash(&root),"writes":["changed",directory],"reads":[],"omitted":false})
        );
    }

    #[test]
    fn short_job_evidence_only_uses_confirmed_command_facts() {
        use super::command_failure_evidence;

        let command = json!({
            "kind":"error", "program":"长".repeat(80), "started":true,
            "termination":"exited", "exit_code":0, "output_persistence_failed":true
        });
        let direct = command_failure_evidence("run_command", &command, 100).unwrap();
        let row: Value = serde_json::from_str(&direct).unwrap();
        assert!(direct.len() <= 100);
        assert_eq!(row["exit_code"], 0);
        assert_eq!(row["output_persistence_failed"], true);
        assert!(row.get("program").is_none());
        let mut script = json!({
            "kind":"workspace_script_result", "value":command,
            "actions":[
                {"id":"action_1","tool":"run_command","status":"unknown","result":command},
                {"id":"action_2","tool":"remote","status":"error","result":command}
            ]
        });
        assert!(command_failure_evidence("run_js", &script, 256).is_none());
        script["actions"][0]["status"] = "error".into();
        let short = command_failure_evidence("run_js", &script, 64).unwrap();
        assert!(short.len() <= 64 && short.contains("action_1") && short.contains("exit_code=0"));
        assert_eq!(
            command_failure_evidence("run_js", &script, 20).as_deref(),
            Some("action_1 exit_code=0")
        );
        assert!(command_failure_evidence("run_js", &script, 1).is_none());
        script["actions"][0]["result"] = json!({"started":true, "output_persistence_failed":true});
        let observed = command_failure_evidence("run_js", &script, 256).unwrap();
        let row: Value = serde_json::from_str(&observed).unwrap();
        assert_eq!(row["started"], true);
        assert!(row.get("termination").is_none());
        assert!(row.get("exit_code").is_none());
        assert!(row.get("signal").is_none());
    }

    #[test]
    fn short_job_evidence_reserves_the_failure_before_fitting_other_whole_receipts() {
        use super::command_failure_evidence;

        let observed = json!({"program":"sh","started":true,"termination":"exited","exit_code":0});
        let mut failed = observed.clone();
        failed["output_persistence_failed"] = true.into();
        let mut large = observed.clone();
        large["program"] = "长".repeat(40).into();
        let mut uncertain = observed.clone();
        uncertain["outcome_unknown"] = true.into();
        let script = json!({
            "kind":"workspace_script_result",
            "actions":[
                {"id":"action_1","tool":"run_command","status":"ok","result":observed},
                {"id":"action_2","tool":"run_command","status":"error","result":failed},
                {"id":"action_3","tool":"run_command","status":"ok","result":large},
                {"id":"action_4","tool":"run_command","status":"unknown","result":observed},
                {"id":"action_5","tool":"run_command","status":"ok","result":uncertain},
                {"id":"action_6","tool":"run_command","status":"blocked","result":observed},
                {"id":"action_7","tool":"remote","status":"ok","result":observed}
            ]
        });
        let first = json!({"action":"action_1","tool":"run_command","program":"sh",
            "termination":"exited","exit_code":0});
        failed["action"] = "action_2".into();
        failed["tool"] = "run_command".into();
        let exact = first.to_string().len() + 1 + failed.to_string().len();
        let lines = |budget| {
            let text = command_failure_evidence("run_js", &script, budget).unwrap();
            assert!(text.len() <= budget);
            text.lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(lines(exact - 1), [failed.clone()]);
        assert_eq!(lines(exact), [first, failed]);
    }

    #[test]
    fn command_receipts_bound_process_fields_and_only_report_started_timeouts() {
        let mut facts = json!({"termination":"timed_out"});
        super::add_process_observations(
            &mut facts,
            &json!({
                "invocation":{"program":"长".repeat(500), "args":["private"]},
                "started":true, "signal":15
            }),
        );
        assert_eq!(
            facts,
            json!({
                "termination":"timed_out","program":"长".repeat(42),"started":true,"signal":15
            })
        );
        let row = |result: &Value| {
            let mut actions = [json!({
                "id":"action_1","tool":"run_command","status":"error","result":result
            })];
            super::project_recovery_evidence(&mut actions)
        };
        assert_eq!(row(&facts).unwrap()[0]["signal"], 15);
        facts["started"] = false.into();
        assert!(row(&facts).is_none());
        let mut cancelled = json!({"termination":"cancelled"});
        super::add_process_observations(
            &mut cancelled,
            &json!({
                "invocation":{"program":"sh","args":["-c","private"]},
                "started":"yes","signal":u64::MAX
            }),
        );
        assert_eq!(cancelled, json!({"termination":"cancelled","program":"sh"}));
        assert!(row(&cancelled).is_none());
    }

    #[test]
    fn projected_unknown_actions_need_no_exit_or_commit_facts() {
        let mut actions = [
            json!({"id":"action_1","tool":"run_command","status":"unknown","result":{}}),
            json!({"id":"action_2","tool":"write_file","status":"unknown","result":{"path":"check.txt"}}),
        ];
        let rows = super::project_recovery_evidence(&mut actions).unwrap();
        assert_eq!(
            rows,
            [
                json!({"action":"action_1","tool":"run_command","status":"unknown"}),
                json!({"action":"action_2","tool":"write_file","status":"unknown","path":"check.txt"}),
            ]
        );
    }

    #[test]
    fn recovery_preserves_observed_paths_and_bounds_the_preview() {
        use WorkspaceScriptActionStatus::{Blocked, Error, Ok};
        use WorkspaceScriptOperation::{EditFile, RemoveFile, WriteFile};

        let make = |n, tool, status, result| WorkspaceScriptActionFacts {
            id: format!("action_{n}"),
            tool,
            status,
            summary: "preview must use structured facts".into(),
            truncated: false,
            result,
        };
        let committed = |path: &str| json!({"path":path,"commit_state":"committed"});
        let long_path = format!("candidate/{}", "长".repeat(500));
        let actions = [
            make(1, WriteFile, Ok, committed("old.txt")),
            make(2, WriteFile, Ok, committed("prior.txt")),
            make(3, WriteFile, Ok, committed("output\n\u{1b}.txt")),
            make(
                4,
                EditFile,
                Error,
                json!({"path":"uncertain.txt","commit_state":"published_unconfirmed"}),
            ),
            make(5, RemoveFile, Ok, committed("deleted.txt")),
            make(6, WriteFile, Blocked, json!({"path":"blocked.txt"})),
            make(7, WriteFile, Ok, committed(&long_path)),
            make(8, WriteFile, Blocked, Value::Null),
        ];
        let mut content = "script failed".to_owned();
        append_recovery_evidence(&mut content, &actions, false);
        let mut stored = serde_json::to_value(&actions).unwrap();
        let projected = super::project_recovery_evidence(stored.as_array_mut().unwrap()).unwrap();
        let decoded: Vec<Value> = content
            .lines()
            .filter(|line| line.starts_with('{'))
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(4, decoded.len(), "{content}");
        assert_eq!(decoded, projected);
        assert_eq!("prior.txt", decoded[0]["path"]);
        assert_eq!("output\n\u{1b}.txt", decoded[1]["path"]);
        assert_eq!("published_unconfirmed", decoded[2]["commit_state"]);
        assert_eq!("remove_file", decoded[3]["tool"]);
        assert!(content.contains("Additional observed results omitted: 2."));
        assert!(!content.contains("blocked.txt"));
        assert!(!content.contains("old.txt"));
        assert!(content.len() < MAX_RECOVERY_ROW_BYTES + 128);
    }
}
