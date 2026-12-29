use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::config::DiscoveryConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    User,
    Project,
}

#[derive(Debug, Clone)]
pub struct DiscoveredEntry {
    pub path: PathBuf,
    pub scope: Scope,
}

impl DiscoveredEntry {
    /// A failed discovery read affects only this directory or file.
    pub(crate) fn best_effort<T>(&self, result: Result<T, impl std::fmt::Display>) -> Option<T> {
        result
            .inspect_err(|error| {
                eprintln!("warning: discovery in {}: {error}", self.path.display());
            })
            .ok()
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Resource {
    Agents,
    Skills,
}

/// In load order. The Prompt catalog sits between external and native presets.
#[derive(Default)]
pub(crate) struct Directories {
    pub external: Vec<DiscoveredEntry>,
    pub native: Vec<DiscoveredEntry>,
}

const SKIP_DIRS: &[&str] = &[
    ".cache", ".cargo", ".local", ".npm", ".nvm", ".pyenv", ".rustup", ".ssh", ".gnupg", ".gconf",
    ".dbus", ".pki", ".icons", ".themes", ".fonts", ".mozilla", ".steam", ".Trash",
];

impl Resource {
    pub(crate) fn discover(
        self,
        data_dir: &Path,
        workspace: &Path,
        config: &DiscoveryConfig,
    ) -> Directories {
        let home = config.auto_discover.then(home::home_dir).flatten();
        self.directories(data_dir, workspace, config, home.as_deref())
    }

    fn directories(
        self,
        data_dir: &Path,
        workspace: &Path,
        config: &DiscoveryConfig,
        home: Option<&Path>,
    ) -> Directories {
        let mut dirs = Directories::default();
        let name = match self {
            Self::Agents => "agents",
            Self::Skills => "skills",
        };
        let mut external = |root: &Path, scope| {
            if matches!(self, Self::Agents) {
                add(&mut dirs.external, root.join("agent"), scope);
            }
            add(&mut dirs.external, root.join(name), scope);
        };

        if config.auto_discover {
            if let Some(home) = home {
                for path in children(&home.join(".config"), |_| true)
                    .into_iter()
                    .chain(children(home, |name| {
                        name.starts_with('.') && !SKIP_DIRS.contains(&name)
                    }))
                {
                    external(&path, Scope::User);
                }
            }
            for path in children(workspace, |name| name.starts_with('.')) {
                external(&path, Scope::Project);
            }
        }
        for path in &config.extra_user_paths {
            external(path, Scope::User);
        }
        for path in &config.extra_project_paths {
            external(path, Scope::Project);
        }

        add(&mut dirs.native, data_dir.join(name), Scope::User);
        add(
            &mut dirs.native,
            workspace.join(".kuku").join(name),
            Scope::Project,
        );

        // Keep the strongest occurrence of a directory, including symlink aliases.
        let mut seen = HashSet::new();
        for layer in [&mut dirs.native, &mut dirs.external] {
            layer.reverse();
            layer.retain(|entry| {
                seen.insert(
                    entry
                        .path
                        .canonicalize()
                        .unwrap_or_else(|_| entry.path.clone()),
                )
            });
            layer.reverse();
        }
        dirs
    }
}

fn add(dirs: &mut Vec<DiscoveredEntry>, path: PathBuf, scope: Scope) {
    if path.is_dir() {
        dirs.push(DiscoveredEntry { path, scope });
    }
}

fn children(dir: &Path, include: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut roots = Vec::new();
    for entry in entries.flatten() {
        // Only the selected data directory and the project's .kuku are native.
        // In particular, do not import ~/.kuku again under a custom KUKU_HOME.
        let file_name = entry.file_name();
        if let Some(name) = file_name.to_str()
            && !name.eq_ignore_ascii_case(".kuku")
            && include(name)
            && entry.path().is_dir()
        {
            roots.push(entry.path());
        }
    }
    roots.sort_unstable();
    roots
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn setup_dir(base: &Path, paths: &[&str]) {
        for p in paths {
            fs::create_dir_all(base.join(p)).unwrap();
        }
    }

    #[test]
    fn discovery_follows_layout_across_ecosystems_in_stable_order() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let data = home.join(".chosen");
        let ws = home.join("workspace");
        setup_dir(
            home,
            &[
                ".kuku/agents",
                ".chosen/agents",
                ".cache/agents",
                ".cargo/agents",
                ".config/editor/agents",
                ".unlisted/agent",
                ".unlisted/skills",
            ],
        );
        setup_dir(
            &ws,
            &[
                ".zeta/agent",
                ".alpha/agents",
                ".kuku/agents",
                ".alpha/skills",
                "plain/agents",
            ],
        );
        let paths =
            |kind: Resource| kind.directories(&data, &ws, &DiscoveryConfig::default(), Some(home));
        let agents = paths(Resource::Agents);
        let list = |dirs: Vec<DiscoveredEntry>| {
            dirs.into_iter()
                .map(|d| (d.scope, d.path))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            list(agents.external),
            [
                (Scope::User, home.join(".config/editor/agents")),
                (Scope::User, home.join(".unlisted/agent")),
                (Scope::Project, ws.join(".alpha/agents")),
                (Scope::Project, ws.join(".zeta/agent")),
            ]
        );
        assert_eq!(
            list(agents.native),
            [
                (Scope::User, data.join("agents")),
                (Scope::Project, ws.join(".kuku/agents")),
            ]
        );
        assert_eq!(
            list(paths(Resource::Skills).external),
            [
                (Scope::User, home.join(".unlisted/skills")),
                (Scope::Project, ws.join(".alpha/skills")),
            ]
        );
    }

    #[test]
    fn disabling_auto_discovery_keeps_native_and_explicit_roots_once() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path();
        let data = ws.join("selected");
        setup_dir(
            ws,
            &[
                ".other/skills",
                ".kuku/skills",
                "selected/skills",
                "shared/skills",
                "local/skills",
            ],
        );
        let config = DiscoveryConfig {
            auto_discover: false,
            extra_user_paths: vec![ws.join("shared"), data.clone(), ws.join("missing")],
            extra_project_paths: vec![ws.join("shared"), ws.join("local")],
        };
        let dirs = Resource::Skills.discover(&data, ws, &config);
        assert_eq!(dirs.native.len(), 2);
        assert_eq!(dirs.native[0].path, data.join("skills"));
        assert_eq!(dirs.native[1].path, ws.join(".kuku/skills"));
        assert_eq!(dirs.external.len(), 2);
        assert_eq!(dirs.external[0].scope, Scope::Project);
        assert_eq!(dirs.external[0].path, ws.join("shared/skills"));
        assert_eq!(dirs.external[1].path, ws.join("local/skills"));
    }
}
