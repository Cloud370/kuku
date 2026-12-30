use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf, Prefix};

use home::env::{self, Env};

use crate::error::{Error, Result};
pub use crate::log::HostKind as HostLogKind;
use crate::session::validate_session_id;

pub(super) const SESSIONS_DIR: &str = "sessions";

/// Resolve the kuku home directory from KUKU_HOME env or platform default.
pub fn kuku_home() -> Result<PathBuf> {
    kuku_home_with_env(&env::OS_ENV)
}

/// Resolve and canonicalize the current working directory as the workspace root.
pub fn current_workspace() -> Result<PathBuf> {
    let cwd = std::env::current_dir()?;
    std::fs::canonicalize(&cwd).map_err(|_| Error::InvalidWorkspacePath(cwd.display().to_string()))
}

fn kuku_home_with_env(env: &dyn Env) -> Result<PathBuf> {
    if let Some(value) = env.var_os("KUKU_HOME") {
        if value.is_empty() {
            return Err(Error::InvalidKukuHome(String::new()));
        }
        return Ok(PathBuf::from(value));
    }

    env::home_dir_with_env(env)
        .map(|home| home.join(".kuku"))
        .ok_or(Error::MissingHomeDirectory)
}

/// Locate project data by resolved workspace path, using the supplied path for offline lookup.
/// Workspace components matching project metadata names (ignoring ASCII case
/// and leading tildes) gain one tilde to keep the mapping reversible.
pub fn project_home(kuku_home: &Path, workspace: &Path) -> Result<PathBuf> {
    if workspace
        .components()
        .any(|part| part == Component::ParentDir)
    {
        return Err(Error::InvalidWorkspacePath(workspace.display().to_string()));
    }
    let resolved = workspace.canonicalize().ok();
    Ok(project_directory(
        kuku_home,
        resolved.as_deref().unwrap_or(workspace),
    ))
}

/// A pending decision names an already resolved workspace. Do not redirect it
/// through a newly created alias, even if another project's contents match.
pub(crate) fn bound_project_home(kuku_home: &Path, workspace: &Path) -> Result<PathBuf> {
    if workspace.canonicalize()? != workspace {
        return Err(Error::InvalidWorkspacePath(workspace.display().to_string()));
    }
    Ok(project_directory(kuku_home, workspace))
}

fn project_directory(kuku_home: &Path, workspace: &Path) -> PathBuf {
    let mut path = kuku_home.join("p");

    for component in workspace.components() {
        match component {
            Component::Prefix(prefix) => push_prefix(&mut path, &prefix),
            Component::Normal(part) => push_workspace_component(&mut path, part),
            Component::RootDir | Component::CurDir | Component::ParentDir => {}
        }
    }

    path
}

fn reserved_component(part: &OsStr) -> Option<&str> {
    part.to_str().filter(|name| {
        let base = name.trim_start_matches('~');
        [
            SESSIONS_DIR,
            "memory.md",
            "memory.json",
            "memory.lock",
            "memory.mode",
            "memory.mode.lock",
            "permission-mode.json",
        ]
        .iter()
        .any(|reserved| base.eq_ignore_ascii_case(reserved))
    })
}

fn push_workspace_component(path: &mut PathBuf, part: &OsStr) {
    if let Some(name) = reserved_component(part) {
        path.push(format!("~{name}"));
    } else {
        path.push(part);
    }
}

fn workspace_component(part: &OsStr) -> &OsStr {
    reserved_component(part)
        .and_then(|name| name.strip_prefix('~'))
        .map_or(part, OsStr::new)
}

/// Reconstruct a workspace path from a project_home directory.
/// Inverse of `project_home` — best-effort, lossy for DeviceNS/Verbatim prefixes.
pub(crate) fn workspace_from_project_home(p_dir: &Path, project_home: &Path) -> PathBuf {
    let rel = project_home.strip_prefix(p_dir).unwrap_or(project_home);
    let mut components = rel.iter().map(workspace_component).peekable();
    let Some(_first) = components.peek().copied() else {
        return PathBuf::from("/");
    };
    #[cfg(windows)]
    {
        let first_str = _first.to_string_lossy();
        if first_str.len() == 1 && first_str.chars().all(|c| c.is_ascii_uppercase()) {
            let _ = components.next();
            let mut result = PathBuf::from(format!("{first_str}:\\"));
            for c in components {
                result.push(c);
            }
            return result;
        }
        if components.clone().count() >= 2 {
            let _first = components.next();
            let second = components.next().unwrap();
            let second_str = second.to_string_lossy();
            if !second_str.is_empty() {
                let mut result = PathBuf::from(format!("\\\\{first_str}\\{second_str}"));
                for c in components {
                    result.push(c);
                }
                return result;
            }
        }
    }

    let mut result = PathBuf::from("/");
    for c in components {
        result.push(c);
    }
    result
}

fn push_prefix(path: &mut PathBuf, prefix: &std::path::PrefixComponent<'_>) {
    match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
            path.push(format!("{}", letter as char));
        }
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            push_workspace_component(path, server);
            push_workspace_component(path, share);
        }
        Prefix::DeviceNS(_) | Prefix::Verbatim(_) => {
            let id: String = prefix
                .as_os_str()
                .to_string_lossy()
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect();
            if !id.is_empty() {
                push_workspace_component(path, OsStr::new(&id));
            }
        }
    }
}

/// Resolve the events.jsonl path for a session within a workspace.
pub fn session_events_path(
    kuku_home: &Path,
    workspace: &Path,
    session_id: &str,
) -> Result<PathBuf> {
    validate_session_id(session_id)?;
    let mut path = project_home(kuku_home, workspace)?;
    path.push(SESSIONS_DIR);
    path.push(session_id);
    path.push("events.jsonl");
    Ok(path)
}

/// Resolve the session log path under KUKU_HOME/logs/session/.
pub fn session_log_path(kuku_home: &Path, session_id: &str) -> Result<PathBuf> {
    crate::log::session_log_path(kuku_home, session_id)
}

/// Resolve the runtime log path under KUKU_HOME/logs/runtime/.
pub fn runtime_log_path(kuku_home: &Path, day: &str) -> Result<PathBuf> {
    crate::log::runtime_log_path(kuku_home, day)
}

/// Resolve the host log path under KUKU_HOME/logs/host/<host>/.
pub fn host_log_path(kuku_home: &Path, host: HostLogKind, day: &str) -> Result<PathBuf> {
    crate::log::host_log_path(kuku_home, host, day)
}

/// Resolve the global memory.md path within kuku home.
pub fn global_memory_path(kuku_home: &Path) -> PathBuf {
    kuku_home.join("memory.md")
}

/// Resolve the project-scoped memory.md path for a workspace.
pub fn project_memory_path(kuku_home: &Path, workspace: &Path) -> Result<PathBuf> {
    let mut path = project_home(kuku_home, workspace)?;
    path.push("memory.md");
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::kuku_home_with_env;
    use super::{HostLogKind, host_log_path, runtime_log_path, session_log_path};
    use crate::error::Error;
    use home::env::Env;
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::io;
    use std::path::PathBuf;

    #[cfg(unix)]
    use std::os::unix::ffi::OsStringExt;

    #[derive(Default)]
    struct MockEnv {
        home_dir: Option<PathBuf>,
        vars: HashMap<&'static str, OsString>,
    }

    impl Env for MockEnv {
        fn home_dir(&self) -> Option<PathBuf> {
            self.home_dir.clone()
        }

        fn current_dir(&self) -> io::Result<PathBuf> {
            Ok(std::env::temp_dir())
        }

        fn var_os(&self, key: &str) -> Option<OsString> {
            self.vars.get(key).cloned()
        }
    }

    #[test]
    fn kuku_home_rejects_empty_kuku_home() {
        let mut env = MockEnv::default();
        env.vars.insert("KUKU_HOME", OsString::new());

        let error = kuku_home_with_env(&env).unwrap_err();

        assert!(matches!(error, Error::InvalidKukuHome(value) if value.is_empty()));
    }

    #[cfg(unix)]
    #[test]
    fn kuku_home_preserves_non_utf8_kuku_home() {
        let raw = OsString::from_vec(vec![
            b'/', b't', b'm', b'p', b'/', 0x80, b'h', b'o', b'm', b'e',
        ]);
        let mut env = MockEnv::default();
        env.vars.insert("KUKU_HOME", raw.clone());
        env.home_dir = Some(PathBuf::from("/should/not/use"));

        assert_eq!(kuku_home_with_env(&env).unwrap(), PathBuf::from(raw));
    }

    #[test]
    fn kuku_home_uses_platform_home_lookup_when_kuku_home_is_unset() {
        let env = MockEnv {
            home_dir: Some(PathBuf::from("/tmp/mock-home")),
            vars: HashMap::new(),
        };

        assert_eq!(
            kuku_home_with_env(&env).unwrap(),
            PathBuf::from("/tmp/mock-home").join(".kuku")
        );
    }

    #[cfg(unix)]
    #[test]
    fn kuku_home_uses_non_utf8_platform_home_losslessly() {
        let raw = OsString::from_vec(vec![
            b'/', b't', b'm', b'p', b'/', 0x80, b'u', b's', b'e', b'r',
        ]);
        let env = MockEnv {
            home_dir: Some(PathBuf::from(raw.clone())),
            vars: HashMap::new(),
        };

        assert_eq!(
            kuku_home_with_env(&env).unwrap(),
            PathBuf::from(raw).join(".kuku")
        );
    }

    #[test]
    fn kuku_home_returns_missing_home_directory_when_platform_lookup_fails() {
        let error = kuku_home_with_env(&MockEnv::default()).unwrap_err();

        assert!(matches!(error, Error::MissingHomeDirectory));
    }

    #[test]
    fn project_home_discards_root_dir_and_cur_dir() {
        let kuku_home = std::env::temp_dir().join("kuku-home");
        let workspace = std::path::PathBuf::from("/code/kuku/example");

        let path = super::project_home(&kuku_home, &workspace).unwrap();

        assert_eq!(path, kuku_home.join("p").join("code/kuku/example"));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_components_are_preserved_next_to_reserved_names() {
        let home = PathBuf::from("/data");
        let workspace =
            PathBuf::from("/sessions").join(OsString::from_vec(b"~sessions\xff".to_vec()));
        let project = super::project_directory(&home, &workspace);
        assert_eq!(
            super::workspace_from_project_home(&home.join("p"), &project),
            workspace
        );
    }

    #[cfg(windows)]
    #[test]
    fn unc_server_and_share_names_use_the_same_workspace_escape() {
        let home = PathBuf::from(r"C:\data");
        let workspace = PathBuf::from(r"\\sessions\~Sessions\docs");
        let project = super::project_directory(&home, &workspace);
        assert_eq!(project, home.join(r"p\~sessions\~~Sessions\docs"));
        assert_eq!(
            super::workspace_from_project_home(&home.join("p"), &project),
            workspace
        );
    }

    #[test]
    fn project_home_rejects_parent_dir_in_workspace() {
        let kuku_home = std::env::temp_dir().join("kuku-home");
        let workspace = std::path::PathBuf::from("/code/../escape");

        let err = super::project_home(&kuku_home, &workspace).unwrap_err();

        assert!(matches!(err, crate::error::Error::InvalidWorkspacePath(_)));
    }

    #[test]
    fn session_log_path_uses_logs_root() {
        let kuku_home = PathBuf::from("/tmp/kuku-home");

        let path = session_log_path(&kuku_home, "sess_123").unwrap();

        assert_eq!(
            path,
            PathBuf::from("/tmp/kuku-home/logs/session/sess_123.jsonl")
        );
    }

    #[test]
    fn runtime_log_path_uses_daily_runtime_layout() {
        let kuku_home = PathBuf::from("/tmp/kuku-home");

        let path = runtime_log_path(&kuku_home, "2026-06-06").unwrap();

        assert_eq!(
            path,
            PathBuf::from("/tmp/kuku-home/logs/runtime/2026-06-06.jsonl")
        );
    }

    #[test]
    fn host_log_path_uses_host_kind_subdirectory() {
        let kuku_home = PathBuf::from("/tmp/kuku-home");

        let path = host_log_path(&kuku_home, HostLogKind::Server, "2026-06-06").unwrap();

        assert_eq!(
            path,
            PathBuf::from("/tmp/kuku-home/logs/host/server/2026-06-06.jsonl")
        );
    }

    #[test]
    fn session_log_path_rejects_invalid_session_id() {
        let kuku_home = PathBuf::from("/tmp/kuku-home");

        let error = session_log_path(&kuku_home, "../outside").unwrap_err();

        assert!(matches!(error, Error::InvalidSessionId(value) if value == "../outside"));
    }

    #[test]
    fn runtime_log_path_rejects_invalid_day_segment() {
        let kuku_home = PathBuf::from("/tmp/kuku-home");

        let error = runtime_log_path(&kuku_home, "2026-06-06/../../etc").unwrap_err();

        assert!(
            matches!(error, Error::InvalidArgument(message) if message.contains("invalid log day segment"))
        );
    }
}
