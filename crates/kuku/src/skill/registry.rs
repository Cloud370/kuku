//! Skill registry with multi-source builder and change detection.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::error::Result;

use serde::{Deserialize, Serialize};

use super::definition::{SkillDefinition, SkillSource};

/// In-memory index of loaded skill definitions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillRegistry {
    definitions: BTreeMap<String, SkillDefinition>,
    names: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    recent_names: Vec<String>,
    hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    docs_bundle: Option<String>,
}

impl SkillRegistry {
    /// Create an empty builder for constructing a registry.
    pub fn builder() -> SkillRegistryBuilder {
        SkillRegistryBuilder::default()
    }

    /// Look up a skill definition by name.
    pub fn get(&self, name: &str) -> Option<&SkillDefinition> {
        self.definitions.get(name)
    }

    /// Return sorted skill names.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    pub(crate) fn listing_names(&self) -> &[String] {
        if self.recent_names.is_empty() {
            &self.names
        } else {
            &self.recent_names
        }
    }

    /// Return all skill definitions.
    pub fn definitions(&self) -> Vec<&SkillDefinition> {
        self.names
            .iter()
            .filter_map(|n| self.definitions.get(n))
            .collect()
    }

    /// Return the number of loaded skills.
    pub fn len(&self) -> usize {
        self.definitions.len()
    }

    /// Return whether no skills are loaded.
    pub fn is_empty(&self) -> bool {
        self.definitions.is_empty()
    }

    /// Return the deterministic hash of the registry.
    pub fn hash(&self) -> &str {
        &self.hash
    }

    pub(crate) async fn materialize_docs(
        &mut self,
        home: &Path,
        stop: Option<&tokio::sync::watch::Receiver<Option<crate::StopSource>>>,
    ) -> Result<()> {
        let Some(path) = self
            .install_docs(home, super::bundle::Verify::Entry, stop)
            .await?
        else {
            return Ok(());
        };
        let path = path.to_str().ok_or_else(|| {
            crate::Error::InvalidArgument("built-in Skill directory must be valid Unicode".into())
        })?;
        let definition = self
            .definitions
            .get_mut(super::bundle::NAME)
            .expect("bundled Skill exists");
        definition.source_path = Some(path.into());
        Ok(())
    }

    pub(crate) async fn verify_docs_references(&self, home: &Path) -> Result<()> {
        self.install_docs(home, super::bundle::Verify::References, None)
            .await?;
        Ok(())
    }

    async fn install_docs(
        &self,
        home: &Path,
        verify: super::bundle::Verify,
        stop: Option<&tokio::sync::watch::Receiver<Option<crate::StopSource>>>,
    ) -> Result<Option<PathBuf>> {
        let Some(version) = self.docs_bundle.as_deref() else {
            return Ok(None);
        };
        let Some(definition) = self.get(super::bundle::NAME) else {
            return Ok(None);
        };
        // Older retained archives did not carry the instruction file. Reconstruct it from
        // the original pinned definition, not from the current build's source.
        let fallback = format!(
            "---\nname: {}\ndescription: {}\n---\n\n{}\n",
            definition.name,
            serde_json::json!(&definition.description),
            definition.instructions,
        );
        Ok(Some(
            super::bundle::materialize(home, version, fallback, verify, stop).await?,
        ))
    }

    pub(crate) fn docs_bundle(&self) -> Option<&str> {
        self.docs_bundle.as_deref()
    }
}

/// Builder for constructing a SkillRegistry from multiple sources.
#[derive(Default)]
pub struct SkillRegistryBuilder {
    definitions: BTreeMap<String, SkillDefinition>,
    docs_bundle: Option<String>,
}

impl SkillRegistryBuilder {
    /// Add a single skill definition to the builder.
    pub fn with_definition(mut self, def: SkillDefinition) -> Self {
        self.add(def);
        self
    }

    pub(super) fn with_docs(mut self) -> Self {
        self.add(super::bundle::definition());
        self.docs_bundle = Some(super::bundle::CURRENT.into());
        self
    }

    /// Load all skills from a directory of SKILL.md files.
    /// Returns an error if the requested directory cannot be opened or enumerated.
    pub fn load_from_dir(mut self, dir: &Path, source: SkillSource) -> Result<Self> {
        let defs = super::loader::load_from_dir(dir, source)?;
        for def in defs {
            self.add(def);
        }
        Ok(self)
    }

    /// Build the registry by scanning workspace and discovery config.
    pub fn build_with_discovery(
        self,
        workspace: &Path,
        config: &crate::config::DiscoveryConfig,
    ) -> Result<Self> {
        let discovered = crate::discovery::discover(workspace, config);
        Ok(self.with_discovered(discovered.skills))
    }

    fn with_discovered(mut self, directories: Vec<crate::discovery::DiscoveredEntry>) -> Self {
        for directory in directories {
            let warn = |error: &std::io::Error| {
                eprintln!(
                    "warning: skill discovery in {}: {error}",
                    directory.path.display()
                );
            };
            let Ok(entries) = super::loader::skill_entries(&directory.path, directory.scope.into())
                .inspect_err(warn)
            else {
                continue;
            };
            for definition in entries.filter_map(|entry| entry.inspect_err(warn).ok()) {
                self.add(definition);
            }
        }
        self
    }

    fn add(&mut self, def: SkillDefinition) {
        self.definitions.insert(def.name.clone(), def);
    }

    /// Finalize the builder into an immutable SkillRegistry.
    pub fn build(self) -> SkillRegistry {
        let mut names: Vec<String> = self.definitions.keys().cloned().collect();
        names.sort();
        let mut ordered = names
            .iter()
            .map(|name| {
                let modified = self
                    .definitions
                    .get(name)
                    .and_then(|definition| definition.source_path.as_deref())
                    .and_then(|directory| {
                        std::fs::metadata(Path::new(directory).join("SKILL.md")).ok()
                    })
                    .and_then(|metadata| metadata.modified().ok());
                (modified, name)
            })
            .collect::<Vec<_>>();
        ordered.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(right.1)));
        let recent_names = if ordered
            .iter()
            .zip(&names)
            .all(|(entry, name)| entry.1 == name)
        {
            vec![]
        } else {
            ordered.into_iter().map(|(_, name)| name.clone()).collect()
        };
        let hash = compute_registry_hash(&self.definitions, &names, self.docs_bundle.as_deref());
        SkillRegistry {
            definitions: self.definitions,
            names,
            recent_names,
            hash,
            docs_bundle: self.docs_bundle,
        }
    }
}

/// Summary of skill additions, updates, and removals between snapshots.
pub struct SkillChanges {
    /// Names of newly added skills.
    pub added: Vec<String>,
    /// Names of skills whose content changed.
    pub updated: Vec<String>,
    /// Names of skills that were removed.
    pub removed: Vec<String>,
}

pub fn detect_skill_changes(old: &SkillRegistry, new: &SkillRegistry) -> Option<SkillChanges> {
    let old_names: std::collections::HashSet<&str> =
        old.names().iter().map(|s| s.as_str()).collect();
    let new_names: std::collections::HashSet<&str> =
        new.names().iter().map(|s| s.as_str()).collect();

    let mut added: Vec<String> = new_names
        .difference(&old_names)
        .map(|name| (*name).to_string())
        .collect();
    let mut removed: Vec<String> = old_names
        .difference(&new_names)
        .map(|s| s.to_string())
        .collect();
    let mut updated: Vec<String> = new_names
        .intersection(&old_names)
        .filter(|name| {
            if **name == super::bundle::NAME
                && let (Some(before), Some(after)) = (old.get(name), new.get(name))
                && before.source == SkillSource::Builtin
                && after.source == SkillSource::Builtin
            {
                // Extraction is local to this open. Compare the entire pinned
                // definition except for its regenerated directory.
                let mut pinned = before.clone();
                pinned.source_path.clone_from(&after.source_path);
                return old.docs_bundle != new.docs_bundle || pinned != *after;
            }
            new.get(name) != old.get(name)
        })
        .map(|name| (*name).to_string())
        .collect();

    added.sort();
    removed.sort();
    updated.sort();

    if added.is_empty() && updated.is_empty() && removed.is_empty() {
        None
    } else {
        Some(SkillChanges {
            added,
            updated,
            removed,
        })
    }
}

fn compute_registry_hash(
    defs: &BTreeMap<String, SkillDefinition>,
    names: &[String],
    docs_bundle: Option<&str>,
) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for name in names {
        if let Some(def) = defs.get(name) {
            hasher.update(name.as_bytes());
            hasher.update(b"|");
            hasher.update(def.compute_hash().as_bytes());
            hasher.update(b"\n");
        }
    }
    if let Some(docs_bundle) = docs_bundle {
        hasher.update(docs_bundle.as_bytes());
    }
    format!("sha256:{:x}", hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_registry() {
        let registry = SkillRegistry::builder().build();
        assert!(registry.is_empty());
        assert_eq!(registry.len(), 0);
        assert!(registry.get("anything").is_none());
    }

    #[test]
    fn disappearing_discovery_directory_preserves_other_skills_and_builtin_help() {
        use crate::discovery::{DiscoveredEntry, Scope};

        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("good");
        std::fs::create_dir_all(good.join("review")).unwrap();
        std::fs::write(
            good.join("review/SKILL.md"),
            "---\nname: review\ndescription: Review\n---\n\nReview a change.",
        )
        .unwrap();
        let missing = dir.path().join("disappeared");
        let directories = [good, missing.clone()].map(|path| DiscoveredEntry {
            path,
            scope: Scope::Project,
        });
        let registry = SkillRegistry::builder()
            .with_discovered(directories.into())
            .with_docs()
            .build();
        assert_eq!(registry.names(), &["kuku-docs", "review"]);
        assert!(
            SkillRegistry::builder()
                .load_from_dir(&missing, SkillSource::Project)
                .is_err()
        );
    }

    #[test]
    fn registry_hash_is_deterministic() {
        let dir = tempfile::tempdir().unwrap();
        let skill_dir = dir.path().join("test-skill");
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: test-skill\ndescription: Test\n---\n\nBody.\n",
        )
        .unwrap();

        let r1 = SkillRegistry::builder()
            .load_from_dir(dir.path(), SkillSource::Project)
            .unwrap()
            .build();
        let r2 = SkillRegistry::builder()
            .load_from_dir(dir.path(), SkillSource::Project)
            .unwrap()
            .build();
        assert_eq!(r1.hash(), r2.hash());
    }

    #[test]
    fn names_are_sorted() {
        let dir = tempfile::tempdir().unwrap();
        for name in &["zebra", "alpha", "middle"] {
            let skill_dir = dir.path().join(name);
            std::fs::create_dir_all(&skill_dir).unwrap();
            std::fs::write(
                skill_dir.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: Skill {name}\n---\n\nBody.\n"),
            )
            .unwrap();
        }

        let registry = SkillRegistry::builder()
            .load_from_dir(dir.path(), SkillSource::Project)
            .unwrap()
            .build();
        assert_eq!(registry.names(), &["alpha", "middle", "zebra"]);
    }

    #[test]
    fn last_writer_wins_on_duplicate_names() {
        let dir1 = tempfile::tempdir().unwrap();
        let dir2 = tempfile::tempdir().unwrap();
        for (dir, desc) in [(&dir1, "first"), (&dir2, "second")] {
            let skill_dir = dir.path().join("dup");
            std::fs::create_dir_all(&skill_dir).unwrap();
            std::fs::write(
                skill_dir.join("SKILL.md"),
                format!("---\nname: dup\ndescription: {desc}\n---\n\nBody.\n"),
            )
            .unwrap();
        }

        let registry = SkillRegistry::builder()
            .load_from_dir(dir1.path(), SkillSource::Project)
            .unwrap()
            .load_from_dir(dir2.path(), SkillSource::Project)
            .unwrap()
            .build();
        assert_eq!(registry.len(), 1);
        assert_eq!(registry.get("dup").unwrap().description, "second");
    }

    #[test]
    fn detect_skill_changes_finds_added_updated_removed() {
        let dir1 = tempfile::tempdir().unwrap();
        let dir2 = tempfile::tempdir().unwrap();
        for (name, desc) in [("tdd", "v1"), ("shared", "v1")] {
            let d = dir1.path().join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(
                d.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: {desc}\n---\n\nBody.\n"),
            )
            .unwrap();
        }
        for (name, desc) in [("shared", "v2"), ("fresh", "new")] {
            let d = dir2.path().join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(
                d.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: {desc}\n---\n\nBody.\n"),
            )
            .unwrap();
        }
        let old = SkillRegistry::builder()
            .load_from_dir(dir1.path(), SkillSource::Project)
            .unwrap()
            .build();
        let new = SkillRegistry::builder()
            .load_from_dir(dir2.path(), SkillSource::Project)
            .unwrap()
            .build();
        let changes = detect_skill_changes(&old, &new).unwrap();
        assert_eq!(changes.added.len(), 1);
        assert_eq!(changes.added[0], "fresh");
        assert_eq!(changes.removed, vec!["tdd".to_string()]);
        assert_eq!(changes.updated.len(), 1);
        assert_eq!(changes.updated[0], "shared");
    }

    #[test]
    fn detect_skill_changes_outputs_are_sorted_by_name() {
        let old = SkillRegistry::builder()
            .with_definition(skill_definition("gamma", "old"))
            .with_definition(skill_definition("delta", "old"))
            .with_definition(skill_definition("shared-b", "old"))
            .with_definition(skill_definition("shared-a", "old"))
            .build();
        let new = SkillRegistry::builder()
            .with_definition(skill_definition("alpha", "new"))
            .with_definition(skill_definition("beta", "new"))
            .with_definition(skill_definition("shared-b", "new"))
            .with_definition(skill_definition("shared-a", "new"))
            .build();

        let changes = detect_skill_changes(&old, &new).unwrap();
        assert_eq!(
            changes
                .added
                .iter()
                .map(|entry| entry.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha", "beta"]
        );
        assert_eq!(
            changes.removed,
            vec!["delta".to_string(), "gamma".to_string()]
        );
        assert_eq!(
            changes
                .updated
                .iter()
                .map(|entry| entry.as_str())
                .collect::<Vec<_>>(),
            vec!["shared-a", "shared-b"]
        );
    }

    fn skill_definition(name: &str, description: &str) -> SkillDefinition {
        let mut definition = SkillDefinition {
            name: name.to_string(),
            description: description.to_string(),
            instructions: format!("{name} instructions"),
            source: SkillSource::Project,
            hash: String::new(),
            source_path: Some(format!("/skills/{name}")),
            license: None,
            compatibility: None,
            metadata: serde_json::Value::Null,
        };
        definition.hash = definition.compute_hash();
        definition
    }
}
