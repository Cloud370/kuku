use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

use super::ScriptOperation;
use crate::execution::InstructionDirs;

/// Only the built-in operation and its matching terminal facts establish access.
/// The prepared target is needed for tail and stream pages without canonical_path.
pub(super) fn file_access(
    operation: &ScriptOperation,
    facts: &Value,
    workspace: &Path,
    prepared_target: Option<&str>,
) -> Option<(String, bool)> {
    use ScriptOperation as Op;
    let kind = facts["kind"].as_str()?;
    let written = match (operation, kind) {
        (Op::ReadFile, "file_content" | "file_tail" | "file_stream")
            if facts["read_by"] == "executor" =>
        {
            false
        }
        (Op::WriteFile, "file_write")
        | (Op::EditFile, "file_edit")
        | (Op::RemoveFile, "file_remove") => true,
        _ => return None,
    };
    if facts["outcome_unknown"] == true || (written && facts["commit_state"] != "committed") {
        return None;
    }
    let canonical = match facts.get("canonical_path") {
        Some(path) => Some(path.as_str()?),
        None if matches!(kind, "file_tail" | "file_stream") => None,
        None => return None,
    };
    let directory = InstructionDirs::file_directory(workspace, canonical, prepared_target)?;
    Some((directory, written))
}

/// Completion order can differ from request order. Keep only the best rank
/// for each retained directory, so even a long script needs at most 32 paths.
#[derive(Default)]
pub(super) struct ScriptDirectories {
    workspace_hash: String,
    ranked: BTreeMap<Reverse<(bool, usize)>, String>,
    omitted: bool,
}

impl ScriptDirectories {
    pub(super) fn insert(
        &mut self,
        workspace: &Path,
        ordinal: usize,
        directory: String,
        written: bool,
    ) {
        if self.workspace_hash.is_empty() {
            self.workspace_hash = InstructionDirs::workspace_hash(workspace);
        }
        if directory.len() > InstructionDirs::MAX_BYTES {
            self.omitted = true;
            return;
        }
        let rank = Reverse((written, ordinal));
        if let Some((&previous, _)) = self.ranked.iter().find(|(_, path)| **path == directory) {
            if previous <= rank {
                return;
            }
            self.ranked.remove(&previous);
        }
        self.ranked.insert(rank, directory);
        if self.ranked.len() > InstructionDirs::MAX_DIRECTORIES {
            self.ranked.pop_last();
            self.omitted = true;
        }
    }

    pub(super) fn snapshot(&self) -> InstructionDirs {
        let mut dirs = InstructionDirs {
            workspace_hash: self.workspace_hash.clone(),
            omitted: self.omitted,
            ..Default::default()
        };
        for (&Reverse((written, _)), directory) in &self.ranked {
            dirs.add(directory, written);
        }
        // Apply the byte budget in priority order, then return request order.
        dirs.writes.reverse();
        dirs.reads.reverse();
        dirs
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::run_js::MAX_SCRIPT_ACTIONS;

    #[cfg(unix)]
    #[test]
    fn instruction_dirs_follow_prepared_links_and_ignore_external_tail_display_paths() {
        use crate::tool::builtin::common::prepare_file_target;
        use serde_json::json;
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap().join("workspace");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(workspace.join("real")).unwrap();
        std::fs::write(workspace.join("real/file"), "text").unwrap();
        std::fs::write(&outside, "text").unwrap();
        symlink(workspace.join("real"), workspace.join("alias")).unwrap();
        symlink(outside, workspace.join("external")).unwrap();
        let observe = |file: &Path| {
            let mut args = json!({"path":file, "tail":1});
            prepare_file_target("read_file", &mut args, &workspace, root.path()).unwrap();
            file_access(
                &ScriptOperation::ReadFile,
                &json!({"kind":"file_tail","path":"file","read_by":"executor"}),
                &workspace,
                args["path"].as_str(),
            )
        };
        assert_eq!(
            observe(Path::new("alias/file")),
            Some(("real".into(), false))
        );
        assert_eq!(observe(&workspace.join("external")), None);
    }

    #[test]
    fn a_late_revisit_has_priority_even_when_it_finishes_first() {
        let mut dirs = ScriptDirectories::default();
        for (ordinal, dir) in ["a", "b", "c", "d", "e", "a"].iter().enumerate().rev() {
            dirs.insert(Path::new("project"), ordinal, dir.to_string(), false);
        }
        assert_eq!(dirs.snapshot().reads, ["b", "c", "d", "e", "a"]);
    }

    #[test]
    fn instruction_dirs_use_request_order_even_when_all_operations_finish_in_reverse() {
        fn collect(order: impl Iterator<Item = usize>) -> InstructionDirs {
            let mut dirs = ScriptDirectories::default();
            for ordinal in order {
                let write = ordinal >= MAX_SCRIPT_ACTIONS - 3;
                let name = match MAX_SCRIPT_ACTIONS - ordinal {
                    1 => "last".to_owned(),
                    2 | 3 => "page-1".to_owned(),
                    _ => format!("page-{ordinal}"),
                };
                dirs.insert(Path::new("project"), ordinal, name, write);
                assert!(dirs.ranked.len() <= InstructionDirs::MAX_DIRECTORIES);
            }
            dirs.snapshot()
        }
        let actions = 0..MAX_SCRIPT_ACTIONS;
        let dirs = collect(actions.clone().rev());
        assert_eq!(dirs, collect(actions));
        assert_eq!(dirs.writes, ["page-1", "last"]);
        assert!(dirs.omitted);
        let reads: Vec<_> = (MAX_SCRIPT_ACTIONS - 33..MAX_SCRIPT_ACTIONS - 3)
            .map(|n| format!("page-{n}"))
            .collect();
        assert_eq!(dirs.reads, reads);
    }
}
