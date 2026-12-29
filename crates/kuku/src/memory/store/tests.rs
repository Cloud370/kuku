use std::fs;
use std::sync::Barrier;

use tempfile::TempDir;

use super::*;
use crate::memory::MemoryOrigin;
use crate::session::project_memory_path;

impl MemoryStore {
    fn apply(&self, change: &MemoryChange, version: &str) -> Result<bool> {
        self.publish(change, Some(version), WritePolicy::Human, |_, _| Ok(()))
            .map(|result| result == WriteOutcome::Saved)
    }

    fn undo(&self, scope: MemoryScope, id: &str) -> Result<bool> {
        self.revert(scope, id, |_, _| Ok(()))
    }
}

struct Fixture {
    _home: TempDir,
    _workspace: TempDir,
    store: MemoryStore,
}

impl Fixture {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(
            &home.path().canonicalize().unwrap(),
            &workspace.path().canonicalize().unwrap(),
            64 * 1024,
        );
        Self {
            _home: home,
            _workspace: workspace,
            store,
        }
    }

    fn path(&self, scope: MemoryScope) -> PathBuf {
        match scope {
            MemoryScope::Global => global_memory_path(&self.store.home),
            MemoryScope::Project => {
                project_memory_path(&self.store.home, &self.store.workspace).unwrap()
            }
        }
    }

    fn apply(&self, change: &MemoryChange) -> Result<bool> {
        let version = self.store.read(change.edit.scope)?.version;
        self.store.apply(change, &version)
    }
}

fn change(scope: MemoryScope, id: &str, before: Option<&str>, after: Option<&str>) -> MemoryChange {
    MemoryChange {
        edit: MemoryEdit {
            scope,
            heading: None,
            before: before.map(str::to_owned),
            after: after.map(str::to_owned),
            reference: None,
        },
        origin: MemoryOrigin {
            id: id.to_owned(),
            session: "first".into(),
            agent: "main".into(),
            turn: 1,
            event: 2,
            excerpt: "example".into(),
            model: "reviewer".into(),
        },
    }
}

#[test]
fn single_item_edits_preserve_handwritten_markdown_in_both_scopes() {
    let original = concat!(
        "# Notes\r\n\r\n## how_to_work\r\n- Keep PRs small.\r\n\r\n",
        "## Local conventions\r\n> Keep this handwritten note.  \r\n\r\n",
        "| OS | Code |\r\n| -- | ---- |\r\n| A | 07 |\r\n\r\n",
        "- Preserve flag --sample.\r\n  - Nested detail.\r\n\r\n",
        "<!--\r\n- Keep PRs small.\r\n-->\r\n",
        "~~~text\r\n- Keep PRs small.\r\n~~~\r\n\r\n",
        "## what_is_true\r\n- Build with A.\r\n",
    );
    for scope in [MemoryScope::Global, MemoryScope::Project] {
        let f = Fixture::new();
        let path = f.path(scope);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, original).unwrap();
        let mut add = change(scope, "add", None, Some("Mention test coverage."));
        add.edit.heading = Some("how_to_work".into());
        assert!(f.apply(&add).unwrap());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            original.replacen(
                "- Keep PRs small.\r\n",
                "- Keep PRs small.\r\n- Mention test coverage.\r\n",
                1
            )
        );
        assert!(f.store.undo(scope, "add").unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert!(
            f.apply(&change(scope, "forget", Some("Keep PRs small."), None))
                .unwrap()
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            original.replacen("- Keep PRs small.\r\n", "", 1)
        );
        assert!(f.store.undo(scope, "forget").unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert!(
            f.apply(&change(
                scope,
                "edit",
                Some("Nested detail."),
                Some("改动。")
            ))
            .unwrap()
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            original.replace("Nested detail.", "改动。")
        );
    }
}

#[test]
fn rejects_collisions_ambiguous_targets_and_stale_versions_without_touching_bytes() {
    let f = Fixture::new();
    let scope = MemoryScope::Global;
    let path = f.path(scope);
    let original = "## Topic\n- Same\n- Parent\n  - Child\n\n## Topic\n- Same\n\n    indented";
    fs::write(&path, original).unwrap();
    for before in ["Same", "Parent", "Missing"] {
        assert!(
            f.apply(&change(scope, "delete", Some(before), None))
                .is_err()
        );
    }
    let mut add = change(scope, "add", None, Some("extra"));
    add.edit.heading = Some("Topic".into());
    assert!(f.apply(&add).is_err());
    assert!(
        f.apply(&change(scope, "inject", None, Some("two\n- lines")))
            .is_err()
    );
    assert!(
        f.store
            .apply(&change(scope, "stale", None, Some("extra")), "old")
            .is_err()
    );
    assert_eq!(fs::read_to_string(path).unwrap(), original);
}

#[test]
fn same_evidence_is_committed_once_and_undo_survives_another_session() {
    let f = Fixture::new();
    let scope = MemoryScope::Project;
    let add = change(scope, "one", None, Some("Use p50."));
    let version = f.store.read(scope).unwrap().version;
    let barrier = Barrier::new(2);
    let attempt = || {
        barrier.wait();
        f.store.apply(&add, &version).unwrap()
    };
    std::thread::scope(|threads| {
        let other = threads.spawn(attempt);
        assert_ne!(attempt(), other.join().unwrap());
    });
    let duplicate = change(scope, "two", None, Some("Use p50."));
    assert!(!f.apply(&duplicate).unwrap());
    let update = change(scope, "three", Some("Use p50."), Some("Use p95."));
    assert!(f.apply(&update).unwrap());
    assert!(f.store.undo(scope, "one").is_err());
    let reopened = MemoryStore::new(&f.store.home, &f.store.workspace, f.store.max_bytes);
    assert_eq!(
        reopened.read(scope).unwrap().entries[0].origin.as_ref(),
        Some(&update.origin)
    );
    assert!(reopened.undo(scope, "three").unwrap());
    assert_eq!(
        reopened.read(scope).unwrap().entries[0].origin.as_ref(),
        Some(&add.origin)
    );
    assert!(reopened.undo(scope, "one").unwrap());
    assert!(!reopened.undo(scope, "one").unwrap());
    assert!(!reopened.apply(&add, &version).unwrap());
    assert!(!reopened.apply(&duplicate, &version).unwrap());
    assert!(reopened.read(scope).unwrap().content.is_empty());
    assert!(!f.path(MemoryScope::Global).exists());
}

#[test]
fn manual_edits_are_authoritative_and_undo_does_not_remove_unrelated_bytes() {
    let f = Fixture::new();
    let scope = MemoryScope::Project;
    let path = f.path(scope);
    let mut add = change(scope, "add", None, Some("Use p50."));
    add.edit.heading = Some("验收与报告".into());
    assert!(f.apply(&add).unwrap());
    let mut text = fs::read_to_string(&path).unwrap();
    text.push_str("\n<!-- Owner -->\n- Keep this.  ");
    fs::write(&path, &text).unwrap();
    assert!(f.store.undo(scope, "add").unwrap());
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        text.replace("- Use p50.\n", "")
    );
    assert!(
        f.apply(&change(scope, "new", None, Some("Original")))
            .unwrap()
    );
    fs::write(&path, "- Manual\n").unwrap();
    let doc = f.store.read(scope).unwrap();
    assert_eq!(doc.content, "- Manual\n");
    assert_eq!(doc.entries[0].origin, None);
    assert!(f.store.undo(scope, "new").is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), doc.content);
}

#[test]
fn changed_missing_and_oversize_sources_leave_only_the_lookup_path_in_model_content() {
    let f = Fixture::new();
    let scope = MemoryScope::Project;
    let relative = "ci/win/Build Steps.md";
    let path = f.store.workspace.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "old flag").unwrap();
    let mut add = change(scope, "add", None, Some("build --old"));
    add.edit.reference = Some(f.store.reference(relative).unwrap());
    assert!(f.apply(&add).unwrap());
    let fresh = f.store.read(scope).unwrap();
    assert!(fresh.content.contains("--old"));
    assert!(!fresh.entries[0].stale);
    let stale = || {
        let doc = f.store.read(scope).unwrap();
        assert_eq!(doc.version, fresh.version);
        assert!(doc.entries[0].stale);
        assert!(doc.content.contains(relative));
        assert!(!doc.content.contains("--old"));
        assert_eq!(fs::read_to_string(f.path(scope)).unwrap(), fresh.content);
    };
    fs::write(&path, "new flag").unwrap();
    stale();
    fs::remove_file(&path).unwrap();
    stale();
    fs::File::create(&path)
        .unwrap()
        .set_len(MAX_SOURCE_BYTES + 1)
        .unwrap();
    stale();
    assert!(f.store.reference(relative).is_err());
    add.edit.scope = MemoryScope::Global;
    assert!(f.apply(&add).is_err());
}

#[test]
fn unsafe_references_and_oversize_writes_are_refused() {
    let f = Fixture::new();
    for path in [
        "../escape",
        "/outside",
        ".ssh/config",
        ".env",
        ".git/config",
    ] {
        assert!(f.store.reference(path).is_err());
    }
    #[cfg(unix)]
    {
        fs::write(f.store.home.join("secret"), "outside").unwrap();
        std::os::unix::fs::symlink(f.store.home.join("secret"), f.store.workspace.join("link"))
            .unwrap();
        assert!(f.store.reference("link").is_err());
    }
    let scope = MemoryScope::Global;
    let large = "x".repeat(f.store.max_bytes);
    assert!(f.apply(&change(scope, "full", None, Some(&large))).is_err());
    assert!(!f.path(scope).exists());
}

#[test]
fn interrupted_undo_is_resolved_by_the_markdown_without_reapplying_it() {
    for published in [false, true] {
        let f = Fixture::new();
        let scope = MemoryScope::Global;
        let add = change(scope, "save", None, Some("Use p50."));
        assert!(f.apply(&add).unwrap());
        let mut snapshot = f.store.open(scope, true).unwrap();
        snapshot.prepare(Action::Undo("save".into()), "").unwrap();
        if published {
            fs::write(f.path(scope), "").unwrap();
        }
        drop(snapshot);
        let recovered = f.store.read(scope).unwrap();
        assert_eq!(recovered.content.is_empty(), published);
        assert!(!f.apply(&add).unwrap());
        assert_eq!(f.store.undo(scope, "save").unwrap(), !published);
    }
}

#[test]
fn external_edit_between_read_and_publication_is_not_overwritten() {
    let f = Fixture::new();
    let scope = MemoryScope::Global;
    let add = change(scope, "save", None, Some("Use p50."));
    assert!(f.apply(&add).unwrap());
    let mut snapshot = f.store.open(scope, true).unwrap();
    let hand_edit = "## Mine\n- Other\n- Use p50.\n";
    fs::write(f.path(scope), hand_edit).unwrap();
    assert!(
        snapshot
            .commit(Action::Undo("save".into()), "", f.store.max_bytes)
            .is_err()
    );
    drop(snapshot);
    let doc = f.store.read(scope).unwrap();
    assert_eq!(doc.content, hand_edit);
    assert_eq!(doc.entries[1].origin.as_ref(), Some(&add.origin));
}

#[test]
fn another_process_can_inspect_and_undo_but_cannot_restore_the_same_edit() {
    let scope = MemoryScope::Project;
    let add = change(scope, "revision", None, Some("Report p50."));
    const TEST: &str = "another_process_can_inspect_and_undo_but_cannot_restore_the_same_edit";
    let f = Fixture::new();
    if crate::test_process::isolate_test(module_path!(), TEST, |command| {
        assert!(f.apply(&add).unwrap());
        command
            .env("KUKU_TEST_MEMORY_HOME", &f.store.home)
            .env("KUKU_TEST_MEMORY_WORKSPACE", &f.store.workspace);
    }) {
        let store = MemoryStore::new(
            Path::new(&std::env::var_os("KUKU_TEST_MEMORY_HOME").unwrap()),
            Path::new(&std::env::var_os("KUKU_TEST_MEMORY_WORKSPACE").unwrap()),
            64 * 1024,
        );
        assert_eq!(
            store.read(scope).unwrap().entries[0].origin,
            Some(add.origin)
        );
        assert!(store.undo(scope, "revision").unwrap());
    } else {
        assert!(f.store.read(scope).unwrap().content.is_empty());
        assert!(!f.apply(&add).unwrap());
    }
}

#[test]
fn replace_only_the_item_body_and_refuse_append_inside_an_open_fence() {
    let f = Fixture::new();
    let scope = MemoryScope::Global;
    let path = f.path(scope);
    let raw = "My ordinary notes\r\n=================\r\n\r\n  *   Old value  \r\n\r\n```md\r\n- Old value";
    fs::write(&path, raw).unwrap();
    let mut edit = change(scope, "edit", Some("Old value"), Some("新值"));
    edit.edit.heading = Some("My ordinary notes".into());
    assert!(f.apply(&edit).unwrap());
    let expected = raw.replacen("Old value", "新值", 1);
    assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    assert!(f.apply(&change(scope, "add", None, Some("More"))).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), expected);
}

#[test]
fn each_markdown_terminator_and_mixed_endings_preserve_every_other_line() {
    for (first, second, third) in [
        ("\r", "\r", "\r"),
        ("\n", "\n", "\n"),
        ("\r\n", "\r\n", "\r\n"),
        ("\r", "\n", "\r\n"),
        ("\r\n", "\r", "\n"),
    ] {
        let f = Fixture::new();
        let scope = MemoryScope::Global;
        let path = f.path(scope);
        let raw = format!("- Delete{first}# Important{second}- Keep{third}");
        fs::write(&path, &raw).unwrap();
        assert!(
            f.apply(&change(scope, "delete", Some("Delete"), None))
                .unwrap()
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("# Important{second}- Keep{third}")
        );
        assert!(f.store.undo(scope, "delete").unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);

        let mut edit = change(scope, "edit", Some("Keep"), Some("Update"));
        edit.edit.heading = Some("Important".into());
        assert!(f.apply(&edit).unwrap());
        let updated = raw.replace("Keep", "Update");
        assert_eq!(fs::read_to_string(&path).unwrap(), updated);
        let mut add = change(scope, "add", None, Some("New"));
        add.edit.heading = Some("Important".into());
        assert!(f.apply(&add).unwrap());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{updated}- New{third}")
        );
    }
}

#[test]
fn save_and_undo_reserve_space_for_longer_stale_source_notices() {
    let mut f = Fixture::new();
    f.store.max_bytes = 256 * 1024;
    let scope = MemoryScope::Project;
    let source = "build-steps.md";
    fs::write(f.store.workspace.join(source), "build").unwrap();
    let mut note = change(scope, "one", None, Some("A"));
    note.edit.reference = Some(f.store.reference(source).unwrap());
    f.apply(&note).unwrap();
    let fresh = f.store.read(scope).unwrap();
    let padding = MAX_DOCUMENT_BYTES - serde_json::to_vec(&fresh).unwrap().len() - 8;
    let correction = change(scope, "two", Some("A"), Some("B"));
    f.apply(&correction).unwrap();
    let path = f.path(scope);
    let raw = format!("{}\n\n- B\n", "x".repeat(padding));
    fs::write(&path, &raw).unwrap();
    f.store.read(scope).unwrap().check_context_size().unwrap();

    // Restoring A would just fit today but drop the whole scope if its source changes.
    note.origin.id = "new".into();
    note.edit.before = Some("B".into());
    assert!(f.apply(&note).is_err());
    assert!(f.store.undo(scope, "two").is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), raw);
    assert!(f.store.receipt(scope, "new").unwrap().is_none());

    fs::write(&path, &raw[128..]).unwrap();
    assert!(f.store.undo(scope, "two").unwrap());
    fs::remove_file(f.store.workspace.join(source)).unwrap();
    let stale = f.store.read(scope).unwrap();
    assert!(stale.entries[0].stale);
    stale.check_context_size().unwrap();
}

#[test]
fn a_write_must_fit_both_the_inspector_and_the_next_context() {
    let mut f = Fixture::new();
    f.store.max_bytes = 256 * 1024;
    for scope in [MemoryScope::Project, MemoryScope::Global] {
        let first = change(scope, "short", None, Some("Report sample size."));
        f.apply(&first).unwrap();
        let before = f.store.read(scope).unwrap();
        for size in [90, 140] {
            let large = change(scope, "long", None, Some(&"x".repeat(size * 1024)));
            assert!(f.apply(&large).is_err());
            assert_eq!(f.store.read(scope).unwrap(), before);
            assert!(f.store.receipt(scope, "long").unwrap().is_none());
        }
    }
}

#[cfg(unix)]
#[test]
fn replacing_a_bound_workspace_by_a_symlink_cannot_redirect_a_decision() {
    let f = Fixture::new();
    let root = tempfile::tempdir().unwrap();
    let original = root.path().canonicalize().unwrap().join("workspace");
    fs::create_dir(&original).unwrap();
    let store = MemoryStore::new(&f.store.home, &original, f.store.max_bytes);
    let scope = MemoryScope::Project;
    let version = store.read(scope).unwrap().version;
    fs::rename(&original, root.path().join("moved")).unwrap();
    std::os::unix::fs::symlink(&f.store.workspace, &original).unwrap();
    let note = change(scope, "accept", None, Some("Use the first project only."));
    assert!(store.apply(&note, &version).is_err());
    assert!(store.set_mode(MemoryMode::Off, || Ok(())).is_err());
    assert!(store.read(scope).is_err());
    assert!(!f.path(scope).exists());
    assert!(!f.store.mode_path().unwrap().exists());
}

#[test]
fn repeated_handwritten_headings_cannot_amplify_inspection_without_bound() {
    let f = Fixture::new();
    let scope = MemoryScope::Global;
    let raw = format!("# {}\n{}", "X".repeat(4096), "- A\n".repeat(256));
    fs::write(f.path(scope), &raw).unwrap();
    assert!(
        f.store
            .read(scope)
            .unwrap_err()
            .to_string()
            .contains("inspection budget")
    );
    assert_eq!(fs::read_to_string(f.path(scope)).unwrap(), raw);
}

#[test]
fn recovery_receipts_distinguish_saved_skipped_and_undone_across_sessions() {
    let f = Fixture::new();
    let scope = MemoryScope::Project;
    let add = change(scope, "save", None, Some("Use p50."));
    assert_eq!(f.store.receipt(scope, "save").unwrap(), None);
    assert!(f.apply(&add).unwrap());
    assert_eq!(
        f.store.receipt(scope, "save").unwrap(),
        Some(Some(add.clone()))
    );
    assert!(
        !f.apply(&change(scope, "duplicate", None, Some("Use p50.")))
            .unwrap()
    );
    assert_eq!(f.store.receipt(scope, "duplicate").unwrap(), None);
    let mut manual = change(scope, "manual", None, Some("Note"));
    manual.origin.model = "user".into();
    assert!(f.apply(&manual).unwrap());
    assert!(f.store.undo(scope, "save").unwrap());
    assert_eq!(f.store.receipt(scope, "save").unwrap(), Some(None));
}

#[test]
fn mode_publication_requires_a_durable_intent_and_the_observed_version() {
    let f = Fixture::new();
    let path = f.store.mode_path().unwrap();
    assert!(
        f.store
            .set_mode(MemoryMode::Auto, || Err(invalid("journal unavailable")))
            .is_err()
    );
    assert!(!path.exists());
    fs::write(&path, "suggest\n").unwrap();
    let result = f.store.set_mode(MemoryMode::Auto, || {
        // An external editor need not take the SDK's project lock.
        fs::write(&path, "off\n")?;
        Ok(())
    });
    assert!(result.is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), "off\n");
}

#[test]
fn publication_checks_project_policy_after_waiting_for_the_document() {
    let f = Fixture::new();
    let scope = MemoryScope::Global;
    let add = change(scope, "save", None, Some("Use p50."));
    let version = f.store.read(scope).unwrap().version;
    let apply = || {
        f.store.publish(
            &add,
            Some(&version),
            WritePolicy::Agent { suggest: false },
            |_, _| Ok(()),
        )
    };
    assert_eq!(
        MemoryMode::for_workspace(&f.store.home, &f.store.workspace).unwrap(),
        MemoryMode::Auto
    );
    fs::write(f.store.home.join("memory.mode"), "suggest\n").unwrap();
    assert_eq!(
        apply().unwrap(),
        WriteOutcome::Suggest {
            version: version.clone(),
            reason: "Project policy requires review"
        }
    );
    f.store.set_mode(MemoryMode::Auto, || Ok(())).unwrap();
    let lock = f.store.open(scope, true).unwrap();
    let barrier = Barrier::new(2);
    std::thread::scope(|threads| {
        let worker = threads.spawn(|| {
            barrier.wait();
            apply()
        });
        barrier.wait();
        f.store.set_mode(MemoryMode::Off, || Ok(())).unwrap();
        drop(lock);
        assert!(
            worker
                .join()
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("off")
        );
    });
    assert!(!f.path(scope).exists());
    assert_eq!(
        MemoryMode::for_workspace(&f.store.home, &f.store.workspace).unwrap(),
        MemoryMode::Off
    );
    assert!(
        f.apply(&change(
            MemoryScope::Project,
            "manual",
            None,
            Some("Manual")
        ))
        .unwrap()
    );
    f.store.set_mode(MemoryMode::Auto, || Ok(())).unwrap();
    assert_eq!(apply().unwrap(), WriteOutcome::Saved);
    assert_eq!(apply().unwrap(), WriteOutcome::Unchanged);
}

#[test]
fn paraphrasing_the_same_file_cannot_duplicate_or_revive_a_lesson() {
    let f = Fixture::new();
    let scope = MemoryScope::Project;
    fs::write(
        f.store.workspace.join("BUILD.md"),
        "Generate the index first",
    )
    .unwrap();
    let mut first = change(
        scope,
        "first",
        None,
        Some("Build the index before running."),
    );
    first.edit.reference = Some(f.store.reference("BUILD.md").unwrap());
    let mut other = change(scope, "second", None, Some("Start by indexing."));
    other.origin.agent = "reviewer".into();
    other.edit.reference = first.edit.reference.clone();
    let automatic = |change| {
        f.store
            .publish(
                change,
                None,
                WritePolicy::Agent { suggest: false },
                |_, _| Ok(()),
            )
            .unwrap()
    };
    assert_eq!(automatic(&first), WriteOutcome::Saved);
    assert!(matches!(automatic(&other), WriteOutcome::Suggest { .. }));
    assert!(f.store.undo(scope, "first").unwrap());
    assert_eq!(automatic(&first), WriteOutcome::Unchanged);
    assert!(matches!(automatic(&other), WriteOutcome::Suggest { .. }));
    assert!(f.store.read(scope).unwrap().entries.is_empty());
    assert!(f.apply(&other).unwrap());
}

#[test]
fn a_busy_document_never_waits_for_a_read_or_locks_out_writers_indefinitely() {
    let f = Fixture::new();
    let scope = MemoryScope::Global;
    let _guard = f.store.open(scope, true).unwrap();
    assert!(
        matches!(f.store.read(scope), Err(Error::Io(error)) if error.kind() == io::ErrorKind::WouldBlock)
    );
    assert!(
        matches!(f.store.open(scope, true), Err(Error::Io(error)) if error.kind() == io::ErrorKind::WouldBlock)
    );
}

#[test]
fn receipt_recovery_never_replays_an_interrupted_markdown_publication() {
    for published in [false, true] {
        let f = Fixture::new();
        let scope = MemoryScope::Project;
        let add = change(scope, "save", None, Some("Use p50."));
        let mut snapshot = f.store.open(scope, true).unwrap();
        let patch = Markdown::parse(&snapshot.raw)
            .edit(&add.edit)
            .unwrap()
            .unwrap();
        let updated = patch.apply(&snapshot.raw).unwrap();
        let record = Revision {
            before: snapshot.version.clone(),
            change: add.clone(),
            previous: None,
            inverse: patch.reverse(),
            version: content_hash(updated.as_bytes()),
        };
        snapshot
            .prepare(Action::Save(Box::new(record)), &updated)
            .unwrap();
        if published {
            fs::write(f.path(scope), &updated).unwrap();
        }
        drop(snapshot);
        assert_eq!(
            f.store.receipt(scope, "save").unwrap(),
            published.then_some(Some(add))
        );
        assert_eq!(f.path(scope).exists(), published);
    }
}

#[test]
fn final_receipt_must_fit_before_either_file_is_published() {
    let f = Fixture::new();
    let scope = MemoryScope::Global;
    // The pending intent stores the ID once. Final lookup keys would push it
    // over the index limit if only the pending bytes were checked.
    let id = "a".repeat(2 * 1024 * 1024);
    assert!(
        f.apply(&change(scope, &id, None, Some("Use p50.")))
            .is_err()
    );
    assert!(!f.path(scope).exists());
    assert!(!f.path(scope).with_extension("json").exists());
}

#[test]
fn a_file_observation_can_only_replace_a_note_from_the_same_project_file() {
    let f = Fixture::new();
    let scope = MemoryScope::Project;
    let path = f.path(scope);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "- Handwritten\n").unwrap();
    let source = f.store.workspace.join("BUILD.md");
    fs::write(&source, "cargo test").unwrap();
    let mut add = change(scope, "add", None, Some("Use cargo test."));
    add.edit.reference = Some(f.store.reference("BUILD.md").unwrap());
    let publish = |proposal: &MemoryChange| {
        let version = f.store.read(scope)?.version;
        f.store.publish(
            proposal,
            Some(&version),
            WritePolicy::Agent { suggest: false },
            |_, _| Ok(()),
        )
    };
    let mut manual = add.clone();
    manual.edit.before = Some("Handwritten".into());
    assert!(publish(&manual).is_err());
    assert_eq!(publish(&add).unwrap(), WriteOutcome::Saved);
    fs::write(&source, "cargo test --workspace").unwrap();
    let mut correction = change(
        scope,
        "fix",
        Some("Use cargo test."),
        Some("Use cargo test --workspace."),
    );
    correction.edit.reference = add.edit.reference;
    assert!(publish(&correction).is_err());
    fs::write(f.store.workspace.join("other.md"), "cargo test --workspace").unwrap();
    correction.edit.reference = Some(f.store.reference("other.md").unwrap());
    assert!(publish(&correction).is_err());
    correction.edit.reference = Some(f.store.reference("BUILD.md").unwrap());
    assert_eq!(publish(&correction).unwrap(), WriteOutcome::Saved);
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        "- Handwritten\n- Use cargo test --workspace.\n"
    );
}

#[test]
fn a_failed_session_intent_does_not_publish_a_note_or_undo() {
    let f = Fixture::new();
    let scope = MemoryScope::Project;
    let add = change(scope, "one", None, Some("Use p50."));
    let fail = |_: &str, _: &str| Err(invalid("writer closed"));
    assert!(
        f.store
            .publish(&add, None, WritePolicy::Human, fail)
            .is_err()
    );
    assert_eq!(f.store.receipt(scope, "one").unwrap(), None);
    assert!(!f.path(scope).exists());
    assert!(f.apply(&add).unwrap());
    assert!(f.store.revert(scope, "one", fail).is_err());
    assert_eq!(f.store.receipt(scope, "one").unwrap(), Some(Some(add)));
    assert_eq!(fs::read_to_string(f.path(scope)).unwrap(), "- Use p50.\n");
}
