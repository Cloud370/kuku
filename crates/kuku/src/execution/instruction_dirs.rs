use std::collections::BTreeMap;
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Workspace directories observed by the host, in priority order within each list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct InstructionDirs {
    pub(crate) workspace_hash: String,
    pub(crate) writes: Vec<String>,
    pub(crate) reads: Vec<String>,
    pub(crate) omitted: bool,
    /// Only populated while consuming a batch. Attach a notice to the first
    /// surviving access, never to a later steering message.
    #[serde(skip)]
    pub(crate) sources: BTreeMap<String, u64>,
}

impl super::InputImage {
    pub(crate) fn bind_source(&mut self, workspace: &Path) {
        self.source_workspace_hash = self
            .source_dir
            .as_ref()
            .map(|_| InstructionDirs::workspace_hash(workspace));
    }

    /// A submitted directory is only meaningful in its original canonical workspace.
    pub fn source_dir_in(&self, workspace: &Path) -> Option<&str> {
        let directory = self.source_dir()?;
        (self.source_workspace_hash.as_ref()? == &InstructionDirs::workspace_hash(workspace))
            .then_some(directory)
    }
}

impl InstructionDirs {
    pub(crate) const MAX_DIRECTORIES: usize = 32;
    // Combined UTF-8 bytes of directory names. Never truncate a path into another target.
    pub(crate) const MAX_BYTES: usize = 8 * 1024;

    pub(crate) fn workspace_hash(root: &Path) -> String {
        format!(
            "sha256:{:x}",
            Sha256::digest(root.as_os_str().as_encoded_bytes())
        )
    }

    /// A detached script can outlive its Agent's workspace selection.
    pub(crate) fn merge_script(&mut self, script: &Self, workspace: &Path, event: u64) {
        if script.workspace_hash != Self::workspace_hash(workspace) {
            return;
        }
        for dir in &script.writes {
            self.add_at(dir, true, event);
        }
        for dir in &script.reads {
            self.add_at(dir, false, event);
        }
        self.omitted |= script.omitted;
    }

    pub(crate) fn is_empty(&self) -> bool {
        !self.omitted && self.writes.is_empty() && self.reads.is_empty()
    }

    /// Use the observed canonical path or, for reads without one, the already
    /// resolved authorization target. Display paths can hide an external root.
    /// Never resolve links again when interpreting a past operation.
    pub(crate) fn file_directory(
        workspace: &Path,
        canonical_path: Option<&str>,
        prepared_target: Option<&str>,
    ) -> Option<String> {
        let file = Path::new(canonical_path.or(prepared_target)?);
        let relative = if canonical_path.is_some() || file.is_absolute() {
            file.strip_prefix(workspace).ok()?
        } else {
            file
        };
        relative.file_name()?;
        normalized_directory(relative.parent()?)
    }

    /// Add in action order. A write upgrades a previous read, displacing the
    /// lowest-priority reads first if a bound would otherwise be exceeded.
    pub(crate) fn add(&mut self, directory: &str, written: bool) {
        self.add_at(directory, written, 0);
    }

    pub(crate) fn add_at(&mut self, directory: &str, written: bool, event: u64) {
        if directory.len() > Self::MAX_BYTES {
            self.omitted = true;
            return;
        }
        let Some(directory) = normalized_directory(Path::new(directory)) else {
            return;
        };
        if event != 0
            && let Some(source) = self.sources.get_mut(&directory)
        {
            *source = (*source).min(event);
        }
        if let Some(index) = self.writes.iter().position(|dir| dir == &directory) {
            if written {
                self.writes[index..].rotate_left(1);
            }
            return;
        }
        let written_bytes = self.writes.iter().map(String::len).sum::<usize>();
        if self.writes.len() >= Self::MAX_DIRECTORIES
            || written_bytes + directory.len() > Self::MAX_BYTES
        {
            self.omitted = true;
            return;
        }
        if let Some(index) = self.reads.iter().position(|read| read == &directory) {
            if !written {
                self.reads[index..].rotate_left(1);
                return;
            }
            self.reads.remove(index);
        }
        let mut bytes = written_bytes + self.reads.iter().map(String::len).sum::<usize>();
        while self.writes.len() + self.reads.len() >= Self::MAX_DIRECTORIES
            || bytes + directory.len() > Self::MAX_BYTES
        {
            self.omitted = true;
            if !written {
                return;
            }
            let dropped = self.reads.pop().expect("writes fit the directory limits");
            bytes -= dropped.len();
            self.sources.remove(&dropped);
        }
        if event != 0 {
            self.sources.entry(directory.clone()).or_insert(event);
        }
        if written {
            self.writes.push(directory);
        } else {
            self.reads.push(directory);
        }
    }
}

fn normalized_directory(path: &Path) -> Option<String> {
    let mut directory = String::new();
    for component in path.components() {
        match component {
            Component::CurDir => continue,
            Component::Normal(name) => {
                if !directory.is_empty() {
                    directory.push('/');
                }
                directory.push_str(name.to_str()?);
            }
            _ => return None,
        }
    }
    if directory.is_empty() {
        directory.push('.');
    }
    Some(directory)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_directories_use_the_resolved_target_and_never_rebase_external_files() {
        let root = std::env::temp_dir().join("workspace");
        let actual = root.join("real/nested/file");
        let outside = root.with_file_name("workspace-other").join("external/file");
        let directory =
            |canonical, target| InstructionDirs::file_directory(&root, canonical, target);
        assert_eq!(
            directory(actual.to_str(), Some("alias/file")).as_deref(),
            Some("real/nested")
        );
        assert_eq!(directory(None, Some("root.txt")).as_deref(), Some("."));
        assert_eq!(directory(outside.to_str(), Some("alias/file")), None);
        assert_eq!(directory(None, outside.to_str()), None);
        assert_eq!(directory(None, Some("safe/../../outside/file")), None);
        assert_eq!(directory(None, Some("safe/..")), None);
    }

    #[test]
    fn revisits_update_priority_without_moving_the_first_confirmed_source() {
        let mut dirs = InstructionDirs::default();
        for (event, name) in (1..).zip(["a", "b", "c", "d", "e", "a"]) {
            dirs.add_at(name, false, event);
        }
        assert_eq!(dirs.reads, ["b", "c", "d", "e", "a"]);
        assert_eq!(dirs.sources["a"], 1);
        dirs.add_at("c", true, 7);
        dirs.add_at("a", true, 8);
        dirs.add_at("c", true, 9);
        dirs.add_at("a", false, 10);
        assert_eq!(dirs.writes, ["a", "c"]);
        assert_eq!(dirs.sources["c"], 3);
    }

    #[test]
    fn writes_upgrade_reads_and_displace_only_lower_priority_directories() {
        let mut dirs = InstructionDirs::default();
        dirs.add("./src//auth", false);
        dirs.add("src/auth", false);
        dirs.add("src/auth", true);
        dirs.add("src/auth", false);
        dirs.add("../outside", true);
        assert_eq!(dirs.writes, ["src/auth"]);
        assert!(dirs.reads.is_empty());
        assert!(!dirs.omitted);

        let full = "字".repeat((InstructionDirs::MAX_BYTES - "src/auth".len()) / 3);
        dirs.add(&full, false);
        assert_eq!(dirs.reads, [full]);
        dirs.add("docs", true);
        assert_eq!(dirs.writes, ["src/auth", "docs"]);
        assert!(dirs.reads.is_empty());
        assert!(dirs.omitted);
        dirs.add(&"x".repeat(InstructionDirs::MAX_BYTES + 1), true);
        assert_eq!(dirs.writes.len(), 2);
    }
}
