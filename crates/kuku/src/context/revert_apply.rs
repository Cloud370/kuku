use std::path::{Path, PathBuf};

use super::{PlannedFile, ensure_path_within_workspace};

#[derive(Debug)]
pub(crate) struct FileRevertTransaction {
    backups: Vec<(PathBuf, Vec<u8>)>,
}

impl FileRevertTransaction {
    pub(crate) fn rollback(self) -> Result<(), std::io::Error> {
        for (path, original) in self.backups.into_iter().rev() {
            crate::tool::builtin::common::write_atomically(&path, &original)?;
        }
        Ok(())
    }
}

pub(crate) fn apply_verified_file_rewind(
    files: &[PlannedFile],
    workspace: &Path,
    session_dir: &Path,
    event_id: u64,
) -> std::io::Result<FileRevertTransaction> {
    apply_files(files, workspace, session_dir, event_id, None)
}

pub(super) fn apply_files(
    files: &[PlannedFile],
    workspace: &Path,
    session_dir: &Path,
    rewind_event_id: u64,
    fail_after: Option<usize>,
) -> std::io::Result<FileRevertTransaction> {
    let canonical_workspace = workspace.canonicalize()?;
    let backup_dir = session_dir.join(format!("pre-revert-{rewind_event_id}"));
    let mut backups = Vec::with_capacity(files.len());
    for file in files {
        let path = &file.path;
        ensure_path_within_workspace(&canonical_workspace, path)?;
        let original = std::fs::read(path)?;
        if crate::tool::builtin::common::content_hash(&original) != file.expected_hash {
            return Err(std::io::Error::other(format!(
                "{} changed after the file preview",
                path.display()
            )));
        }
        let relative = path
            .strip_prefix(&canonical_workspace)
            .map_err(std::io::Error::other)?;
        let backup_path = backup_dir.join(relative);
        if let Some(parent) = backup_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(backup_path, &original)?;
        backups.push((path.clone(), original));
    }
    let transaction = FileRevertTransaction { backups };
    let apply_result = (|| {
        for (index, file) in files.iter().enumerate() {
            match &file.restore {
                Some(content) => {
                    crate::tool::builtin::common::write_atomically(&file.path, content.as_bytes())?
                }
                None => std::fs::remove_file(&file.path)?,
            }
            if fail_after == Some(index + 1) {
                return Err(std::io::Error::other("injected file restore failure"));
            }
        }
        Ok(())
    })();
    if let Err(error) = apply_result {
        return match transaction.rollback() {
            Ok(()) => Err(error),
            Err(rollback_error) => Err(std::io::Error::other(format!(
                "file restore failed ({error}) and workspace rollback failed ({rollback_error})"
            ))),
        };
    }
    Ok(transaction)
}
