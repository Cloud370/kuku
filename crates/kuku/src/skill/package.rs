//! Packages supply Skill directories. Resolve overrides before reading a Skill.
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;

use crate::discovery::{DiscoveredEntry, Scope};
use crate::error::{Error, Result};

pub(super) fn discover(kuku_home: &Path, workspace: &Path) -> Result<Vec<DiscoveredEntry>> {
    let mut packages = BTreeMap::new();
    scan(&kuku_home.join("packages"), Scope::User, &mut packages)?;
    scan(
        &workspace.join(".kuku").join("packages"),
        Scope::Project,
        &mut packages,
    )?;
    let mut skill_dirs = Vec::new();
    for entry in packages.into_values() {
        match entry.path.metadata() {
            Ok(metadata) if metadata.is_dir() => skill_dirs.push(entry),
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    // Load project Skills last so they win name conflicts across packages.
    skill_dirs.sort_by_key(|entry| entry.scope == Scope::Project);
    Ok(skill_dirs)
}

fn scan(dir: &Path, scope: Scope, packages: &mut BTreeMap<String, DiscoveredEntry>) -> Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let root = entry?.path();
        if !root.is_dir() {
            continue;
        }
        let path = root.join("kuku.toml");
        match path.metadata() {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => {
                return Err(Error::PackageManifest(
                    path,
                    "expected a regular file".into(),
                ));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(Error::PackageManifest(
                    path,
                    format!("cannot read: {error}"),
                ));
            }
        }
        let content = std::fs::read_to_string(&path).map_err(|error| {
            Error::PackageManifest(path.clone(), format!("cannot read: {error}"))
        })?;
        let name = package_name(&content, &path)?;
        // A project package replaces the entire user package, even if it has no Skills.
        packages.insert(
            name,
            DiscoveredEntry {
                path: root.join("skills"),
                scope,
            },
        );
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    package: Package,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    #[serde(rename = "version")]
    _version: String,
}

const NAME_PATTERN: &str = r"^[a-z][a-z0-9-]{0,63}$";
static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(NAME_PATTERN).unwrap());

/// Validate the manifest before using its name to resolve package precedence.
fn package_name(content: &str, path: &Path) -> Result<String> {
    let invalid = |message| Error::PackageManifest(path.to_path_buf(), message);
    let manifest: Manifest = toml::from_str(content)
        .map_err(|error| invalid(format!("TOML parse error: {}", error.message())))?;
    let name = manifest.package.name;
    if !NAME.is_match(&name) {
        return Err(invalid(format!(
            "invalid package name '{name}': must match {NAME_PATTERN}"
        )));
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(dir: &Path, name: &str) -> std::path::PathBuf {
        let root = dir.join("packages").join(name);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("kuku.toml"),
            format!("[package]\nname = '{name}'\nversion = '1.0.0'\n"),
        )
        .unwrap();
        root
    }

    #[test]
    fn discover_package_skills_with_project_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let workspace = dir.path().join("workspace");
        let project = workspace.join(".kuku");
        let load = || discover(&home, &workspace);
        assert!(load().unwrap().is_empty());

        let user = package(&home, "user").join("skills");
        let shared = package(&home, "shared").join("skills");
        let local = package(&project, "local").join("skills");
        for path in [&user, &shared, &local] {
            std::fs::create_dir(path).unwrap();
        }
        let replacement = package(&project, "shared").join("skills");
        let dirs = load().unwrap();
        assert_eq!(dirs.len(), 2);
        assert_eq!(dirs[0].path, user);
        assert_eq!(dirs[0].scope, Scope::User);
        assert_eq!(dirs[1].path, local);
        assert_eq!(dirs[1].scope, Scope::Project);

        std::fs::create_dir(&replacement).unwrap();
        let dirs = load().unwrap();
        assert_eq!(dirs.len(), 3);
        assert!(dirs.iter().any(|entry| entry.path == replacement));
        assert!(!dirs.iter().any(|entry| entry.path == shared));
    }

    #[test]
    fn reject_unsupported_package_sections_even_without_skills() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let path = package(&home, "guard").join("kuku.toml");
        for declaration in [
            "[[hooks]]\nevent = 'tool.pre_execute'\ncommand = 'guard.sh'",
            "hooks = []",
            "[hooks]",
            "[tools]",
        ] {
            std::fs::write(
                &path,
                format!("{declaration}\n[package]\nname = 'guard'\nversion = '1.0.0'"),
            )
            .unwrap();
            let error = discover(&home, dir.path()).unwrap_err();
            assert!(
                matches!(error, Error::PackageManifest(ref file, ref message)
                if file == &path && message.contains("unknown field"))
            );
        }
    }
    #[test]
    fn require_package_identity_and_allow_descriptive_metadata() {
        let path = Path::new("kuku.toml");
        let valid = "[package]\nname = 'test-pkg'\nversion = '1.0.0'\ndescription = 'Test'";
        assert_eq!(package_name(valid, path).unwrap(), "test-pkg");
        assert!(package_name(&valid.replace("test-pkg", "Invalid_Name"), path).is_err());
        assert!(package_name("[package]\nname = 'test-pkg'", path).is_err());
    }
}
