use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use crate::context::{InstructionSource, ToolSchema};
use crate::permission::{AuthorizationDecision, ToolAuthorization, ToolAuthorizer};
use crate::query::types::TurnState;
use crate::tool::builtin::common::{
    content_hash, context_directory, context_file_target, is_io_limit, read_file_as_utf8_bounded,
};

const OVERRIDE: &str = "AGENTS.override.md";

// Context reads use the built-in definition even for an Agent that cannot
// invoke read_file itself. This does not add anything to the Agent's tools.
static READ_FILE: LazyLock<ToolSchema> = LazyLock::new(|| {
    let definition = crate::tool::registry::session_registry(false)
        .into_iter()
        .find(|tool| tool.name == "read_file")
        .expect("the built-in registry defines read_file");
    crate::query::runtime_tools::schema(&definition)
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::query) enum InstructionError {
    Unavailable,
    TooLarge,
}

impl From<io::Error> for InstructionError {
    fn from(error: io::Error) -> Self {
        if is_io_limit(&error) {
            Self::TooLarge
        } else {
            Self::Unavailable
        }
    }
}

pub(in crate::query) struct InstructionReader {
    workspace: PathBuf,
    session_id: String,
    agent: String,
    source: crate::InputSource,
    authorizer: Arc<dyn ToolAuthorizer>,
}

impl InstructionReader {
    pub(in crate::query) fn new(pending: &TurnState) -> Self {
        Self {
            workspace: pending.workspace.clone(),
            session_id: pending.session_id.clone(),
            agent: pending.conversation.as_str().to_owned(),
            source: pending.input_source.clone(),
            authorizer: pending.session.inner.options.authorizer.clone(),
        }
    }

    pub(in crate::query) fn read(
        &self,
        scope: &str,
        max_bytes: usize,
    ) -> Result<Vec<InstructionSource>, InstructionError> {
        let Some(directory) = context_directory(&self.workspace, scope)? else {
            return Ok(Vec::new());
        };
        let mut sources = Vec::<InstructionSource>::new();
        let mut targets = Vec::new();
        let mut unavailable_override = false;
        for (name, kind) in [
            (OVERRIDE, "agents"),
            ("AGENTS.md", "agents"),
            ("CLAUDE.md", "claude"),
        ] {
            let path = directory.join(name);
            let content = match self.load(&path, &mut targets, max_bytes) {
                Ok(Some(content)) => content,
                Ok(None) => continue,
                Err(InstructionError::Unavailable) if name == OVERRIDE => {
                    unavailable_override = true;
                    continue;
                }
                Err(error) => return Err(error),
            };
            if content.trim().is_empty() || sources.iter().any(|source| source.content == content) {
                continue;
            }
            sources.push(InstructionSource {
                path: path
                    .into_os_string()
                    .into_string()
                    .map_err(|_| InstructionError::Unavailable)?,
                kind: kind.into(),
                hash: content_hash(content.as_bytes()),
                content,
            });
            if name == OVERRIDE {
                break;
            }
        }
        // An unreadable override permits the base rules, but cannot by itself
        // establish that the directory's earlier rules have been removed.
        if unavailable_override && sources.is_empty() {
            return Err(InstructionError::Unavailable);
        }
        Ok(sources)
    }

    fn load(
        &self,
        path: &Path,
        targets: &mut Vec<PathBuf>,
        max_bytes: usize,
    ) -> Result<Option<String>, InstructionError> {
        let Some(target) = context_file_target(&self.workspace, path)? else {
            return Ok(None);
        };
        if targets.contains(&target) {
            return Ok(None);
        }
        // A fallback alias must not retry a denied override under another name.
        targets.push(target.clone());
        let action = ToolAuthorization {
            session_id: self.session_id.clone(),
            agent: self.agent.clone(),
            source: self.source.clone(),
            tool_call_id: format!("instruction-{}", uuid::Uuid::new_v4().simple()),
            tool: READ_FILE.clone(),
            binding: None,
            args: serde_json::json!({"path": target}),
            workspace: self.workspace.clone(),
        };
        // Only an immediate allow can supply automatic context. Never create
        // an approval request or copy host diagnostics into a model notice.
        if !matches!(
            self.authorizer.authorize(&action),
            Ok(AuthorizationDecision::Allow)
        ) {
            return Err(InstructionError::Unavailable);
        }
        if context_file_target(&self.workspace, path)?.as_ref() != Some(&target) {
            return Err(InstructionError::Unavailable);
        }
        let content =
            read_file_as_utf8_bounded(&self.workspace.join(&target), max_bytes, &|| false)?;
        Ok(Some(content))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Mutex;

    use super::*;
    use crate::permission::TrustedLocal;

    fn reader(workspace: &Path) -> InstructionReader {
        InstructionReader {
            workspace: workspace.canonicalize().unwrap(),
            session_id: "session".into(),
            agent: "worker".into(),
            source: crate::InputSource::User,
            authorizer: Arc::new(TrustedLocal),
        }
    }

    #[derive(Debug)]
    struct Policy {
        decision: Option<AuthorizationDecision>,
        actions: Mutex<Vec<ToolAuthorization>>,
    }

    impl Policy {
        fn new(decision: Option<AuthorizationDecision>) -> Arc<Self> {
            Arc::new(Self {
                decision,
                actions: Mutex::default(),
            })
        }
    }

    impl ToolAuthorizer for Policy {
        fn authorize(&self, action: &ToolAuthorization) -> crate::Result<AuthorizationDecision> {
            self.actions.lock().unwrap().push(action.clone());
            self.decision
                .ok_or_else(|| crate::Error::InvalidArgument("private host diagnostic".into()))
        }
    }

    #[tokio::test]
    async fn uses_turn_identity_without_dispatching_or_requesting_approval() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let policy = Policy::new(Some(AuthorizationDecision::Defer));
        let mut options =
            crate::SessionOptions::new(&root, root.join("data"), crate::config::test_config());
        options.authorizer = policy.clone();
        let session = crate::Session::open(options).await.unwrap();
        let (execution, turn) = session.begin_test_turn("main");
        let mut setup = session
            .turn_setup(
                "main",
                crate::AgentConfig {
                    no_skills: true,
                    tools: Some(Vec::new()),
                    ..Default::default()
                },
            )
            .unwrap();
        setup.input_source = crate::InputSource::External("trigger".into());
        let (_stop, cancel) = tokio::sync::watch::channel(None);
        let pending = setup
            .start_turn(execution, turn, &cancel)
            .await
            .unwrap()
            .work;
        let reader = InstructionReader::new(&pending);
        fs::write(root.join("AGENTS.md"), "confidential").unwrap();
        let result = tokio::task::spawn_blocking(move || reader.read(".", 128))
            .await
            .unwrap();
        assert_eq!(result, Err(InstructionError::Unavailable));
        let actions = policy.actions.lock().unwrap();
        assert_eq!(actions.len(), 1);
        let action = &actions[0];
        assert_eq!(action.session_id, session.id());
        assert_eq!(action.agent, "main");
        assert_eq!(action.source, pending.input_source);
        assert_eq!(action.workspace, root);
        assert_eq!(action.tool.name, "read_file");
        assert_eq!(
            action.tool.input_schema["required"],
            serde_json::json!(["path"])
        );
        assert!(action.binding.is_none());
        assert_eq!(action.args, serde_json::json!({"path":"AGENTS.md"}));
        assert!(!action.tool_call_id.is_empty());
        assert!(session.events(execution, 16).unwrap().is_empty());
    }

    #[test]
    fn authorization_failures_are_distinct_from_missing_or_over_budget_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut reader = reader(dir.path());
        let file = dir.path().join("AGENTS.md");
        for decision in [
            Some(AuthorizationDecision::Deny),
            Some(AuthorizationDecision::Defer),
            None,
        ] {
            let policy = Policy::new(decision);
            reader.authorizer = policy.clone();
            assert_eq!(reader.read(".", 0), Ok(Vec::new()));
            assert_eq!(reader.read("gone/sub", 0), Ok(Vec::new()));
            assert!(policy.actions.lock().unwrap().is_empty());
            fs::write(&file, "private").unwrap();
            assert_eq!(reader.read(".", 0), Err(InstructionError::Unavailable));
            assert_eq!(policy.actions.lock().unwrap().len(), 1);
            fs::remove_file(&file).unwrap();
            assert_eq!(reader.read(".", 0), Ok(Vec::new()));
        }
    }

    #[test]
    fn missing_blank_or_unreadable_override_restores_base_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut reader = reader(dir.path());
        let nested = reader.workspace.join("src");
        fs::create_dir(&nested).unwrap();
        fs::write(reader.workspace.join("AGENTS.md"), "root").unwrap();
        fs::write(nested.join("AGENTS.md"), "agents baseline").unwrap();
        fs::write(nested.join("CLAUDE.md"), "claude baseline").unwrap();
        let override_path = nested.join(OVERRIDE);
        for body in [None, Some(b" \n".as_slice()), Some(b"\xff".as_slice())] {
            if let Some(body) = body {
                fs::write(&override_path, body).unwrap();
            }
            let sources = reader.read("./src", 128).unwrap();
            assert_eq!(
                sources
                    .iter()
                    .map(|source| source.content.as_str())
                    .collect::<Vec<_>>(),
                ["agents baseline", "claude baseline"]
            );
            assert_eq!(sources[0].kind, "agents");
            assert_eq!(sources[1].kind, "claude");
        }
        let policy = Policy::new(Some(AuthorizationDecision::Allow));
        reader.authorizer = policy.clone();
        fs::write(&override_path, "  local\n").unwrap();
        assert_eq!(
            reader.read("src", 8).unwrap(),
            [InstructionSource {
                path: override_path.to_str().unwrap().into(),
                kind: "agents".into(),
                hash: content_hash(b"  local\n"),
                content: "  local\n".into(),
            }]
        );
        assert_eq!(policy.actions.lock().unwrap().len(), 1);
        assert_eq!(reader.read("src", 7), Err(InstructionError::TooLarge));
        assert_eq!(reader.read(".", 4).unwrap()[0].content, "root");
        fs::remove_dir_all(&nested).unwrap();
        assert_eq!(reader.read("src", 128), Ok(Vec::new()));
    }

    #[test]
    fn limits_each_file_independently_and_reports_unreadable_sources() {
        let dir = tempfile::tempdir().unwrap();
        let reader = reader(dir.path());
        let agents = dir.path().join("AGENTS.md");
        let claude = dir.path().join("CLAUDE.md");
        fs::write(&agents, "好").unwrap();
        fs::write(&claude, "好").unwrap();
        let sources = reader.read(".", 3).unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].kind, "agents");
        fs::write(&claude, "abc").unwrap();
        assert_eq!(reader.read(".", 6).unwrap().len(), 2);
        assert_eq!(reader.read(".", 3).unwrap().len(), 2);
        assert_eq!(reader.read(".", 2), Err(InstructionError::TooLarge));
        fs::write(&claude, [0xff]).unwrap();
        assert_eq!(reader.read(".", 128), Err(InstructionError::Unavailable));
        fs::remove_file(&agents).unwrap();
        fs::rename(&claude, dir.path().join(OVERRIDE)).unwrap();
        assert_eq!(reader.read(".", 128), Err(InstructionError::Unavailable));
    }

    #[test]
    fn rejects_absolute_parent_protected_and_non_directory_scopes() {
        let dir = tempfile::tempdir().unwrap();
        let reader = reader(dir.path());
        fs::write(dir.path().join("file"), "").unwrap();
        for invalid in [
            "",
            "..",
            "sub/../.",
            ".git",
            "nested/.ssh",
            "file",
            reader.workspace.to_str().unwrap(),
        ] {
            assert_eq!(
                reader.read(invalid, 128),
                Err(InstructionError::Unavailable),
                "{invalid}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn authorizes_one_resolved_target_and_keeps_the_first_logical_source() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let mut reader = reader(dir.path());
        let policy = Policy::new(Some(AuthorizationDecision::Allow));
        reader.authorizer = policy.clone();
        let root = &reader.workspace;
        fs::create_dir(root.join("src")).unwrap();
        symlink("src", root.join("alias")).unwrap();
        fs::write(root.join("policy.md"), "shared").unwrap();
        symlink("../policy.md", root.join("src/AGENTS.md")).unwrap();
        symlink("AGENTS.md", root.join("src/CLAUDE.md")).unwrap();
        let sources = reader.read("alias", 6).unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].content, "shared");
        assert_eq!(Path::new(&sources[0].path), root.join("alias/AGENTS.md"));
        let actions = policy.actions.lock().unwrap();
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].args, serde_json::json!({"path":"policy.md"}));
    }

    #[cfg(unix)]
    #[test]
    fn a_denied_override_is_not_retried_through_a_base_alias() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let mut reader = reader(dir.path());
        let policy = Policy::new(Some(AuthorizationDecision::Deny));
        reader.authorizer = policy.clone();
        fs::write(dir.path().join("AGENTS.md"), "private").unwrap();
        symlink("AGENTS.md", dir.path().join(OVERRIDE)).unwrap();
        assert_eq!(reader.read(".", 128), Err(InstructionError::Unavailable));
        assert_eq!(policy.actions.lock().unwrap().len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn external_protected_and_dangling_links_never_reach_the_host() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let mut reader = reader(dir.path());
        let policy = Policy::new(Some(AuthorizationDecision::Allow));
        reader.authorizer = policy.clone();
        let root = &reader.workspace;
        fs::write(outside.path().join("AGENTS.md"), "external").unwrap();
        fs::write(root.join(".env"), "protected").unwrap();
        fs::create_dir(root.join(".git")).unwrap();
        fs::write(root.join(".git/AGENTS.md"), "protected").unwrap();
        symlink(outside.path(), root.join("external")).unwrap();
        symlink(".git", root.join("protected")).unwrap();
        symlink("missing", root.join("dangling")).unwrap();
        for scope in ["external", "protected", "dangling/sub"] {
            assert_eq!(reader.read(scope, 128), Err(InstructionError::Unavailable));
        }
        let file = root.join("AGENTS.md");
        for target in [
            outside.path().join("AGENTS.md"),
            root.join(".env"),
            root.join("missing"),
            root.join("dangling"),
        ] {
            symlink(target, &file).unwrap();
            assert_eq!(reader.read(".", 128), Err(InstructionError::Unavailable));
            fs::remove_file(&file).unwrap();
        }
        assert!(policy.actions.lock().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn authorization_does_not_follow_a_retargeted_source() {
        use std::os::unix::fs::symlink;

        #[derive(Debug)]
        struct Retarget;

        impl ToolAuthorizer for Retarget {
            fn authorize(
                &self,
                action: &ToolAuthorization,
            ) -> crate::Result<AuthorizationDecision> {
                assert_eq!(action.args["path"], "permitted.md");
                let path = action.workspace.join("AGENTS.md");
                fs::remove_file(&path)?;
                symlink("private.md", path)?;
                Ok(AuthorizationDecision::Allow)
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let mut reader = reader(dir.path());
        reader.authorizer = Arc::new(Retarget);
        fs::write(dir.path().join("permitted.md"), "permitted").unwrap();
        fs::write(dir.path().join("private.md"), "private").unwrap();
        symlink("permitted.md", dir.path().join("AGENTS.md")).unwrap();
        assert_eq!(reader.read(".", 128), Err(InstructionError::Unavailable));
    }

    #[cfg(unix)]
    #[test]
    fn opening_the_authorized_target_rejects_replaced_parents_and_files() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("AGENTS.md"), "private").unwrap();
        symlink(outside.path(), root.join("src")).unwrap();
        assert!(read_file_as_utf8_bounded(&root.join("src/AGENTS.md"), 128, &|| false).is_err());
        symlink(outside.path().join("AGENTS.md"), root.join("AGENTS.md")).unwrap();
        assert!(read_file_as_utf8_bounded(&root.join("AGENTS.md"), 128, &|| false).is_err());
    }
}
