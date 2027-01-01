use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct PromptAsset {
    pub path: String,
    pub text: String,
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct PromptCatalog {
    pub system: PromptAsset,
    /// Templates for the stable prelude and runtime system notices.
    pub blocks: BTreeMap<String, PromptAsset>,
    /// agent identity files: "main", "review", "explore", + user-defined
    pub agents: BTreeMap<String, PromptAsset>,
    /// Memory data wrappers for global and project notes.
    pub memory: BTreeMap<String, PromptAsset>,
    /// Runtime templates for notices, permissions, and Session compaction.
    pub runtime: BTreeMap<String, PromptAsset>,
    /// Tool descriptions, including "ask-user" and "run-js".
    pub tools: BTreeMap<String, PromptAsset>,
}

impl PromptCatalog {
    pub(super) fn template_asset(&self, name: &str) -> Option<&PromptAsset> {
        if name == "system.md" {
            return Some(&self.system);
        }
        let (group, file) = name.split_once('/')?;
        let assets = match group {
            "blocks" => &self.blocks,
            "agents" => &self.agents,
            "memory" => &self.memory,
            "runtime" => &self.runtime,
            "tools" => &self.tools,
            _ => return None,
        };
        assets.get(file.strip_suffix(".md")?)
    }

    /// Load prompt catalog from a directory, falling back to embedded for missing files.
    pub fn load_from_dir(dir: &Path) -> crate::error::Result<PromptCatalog> {
        let builtin = builtin_prompt_catalog();
        Ok(PromptCatalog {
            system: load_or_fallback(dir, "system.md", builtin.system)?,
            blocks: load_subdir_map(dir, "blocks", builtin.blocks)?,
            agents: load_subdir_map(dir, "agents", builtin.agents)?,
            memory: load_subdir_map(dir, "memory", builtin.memory)?,
            runtime: load_subdir_map(dir, "runtime", builtin.runtime)?,
            tools: load_subdir_map(dir, "tools", builtin.tools)?,
        })
    }
}

pub fn load_prompt_template(dir: &Path, name: &str) -> crate::error::Result<String> {
    let path = dir.join(format!("{name}.md"));
    std::fs::read_to_string(&path).map_err(|e| {
        crate::error::Error::PromptRender(format!(
            "failed to load prompt template {}: {e}",
            path.display()
        ))
    })
}

pub fn builtin_prompt_catalog() -> PromptCatalog {
    macro_rules! p {
        ($subdir:literal, $name:literal) => {
            asset(
                concat!("prompts/", $subdir, "/", $name, ".md"),
                include_str!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/prompts/",
                    $subdir,
                    "/",
                    $name,
                    ".md"
                )),
            )
        };
    }
    PromptCatalog {
        system: asset(
            "prompts/system.md",
            include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/prompts/system.md")),
        ),
        blocks: {
            let mut m = BTreeMap::new();
            m.insert("project-policy".into(), p!("blocks", "project-policy"));
            m.insert("models".into(), p!("blocks", "models"));
            m.insert("delegation".into(), p!("blocks", "delegation"));
            m.insert("tool-guidance".into(), p!("blocks", "tool-guidance"));
            m.insert("memory".into(), p!("blocks", "memory"));
            m.insert("system-notice".into(), p!("blocks", "system-notice"));
            m
        },
        agents: {
            let mut m = BTreeMap::new();
            m.insert("main".into(), p!("agents", "main"));
            m.insert("review".into(), p!("agents", "review"));
            m.insert("explore".into(), p!("agents", "explore"));
            m
        },
        memory: {
            let mut m = BTreeMap::new();
            m.insert("global".into(), p!("memory", "global"));
            m.insert("project".into(), p!("memory", "project"));
            m
        },
        runtime: {
            let mut m = BTreeMap::new();
            m.insert("context".into(), p!("runtime", "context"));
            m.insert(
                "project-instructions".into(),
                p!("runtime", "project-instructions"),
            );
            m.insert("current-date".into(), p!("runtime", "current-date"));
            m.insert("question-pending".into(), p!("runtime", "question-pending"));
            m.insert("permission-mode".into(), p!("runtime", "permission-mode"));
            m.insert("agent-behavior".into(), p!("runtime", "agent-behavior"));
            m.insert("settings".into(), p!("runtime", "settings"));
            m.insert("model-modalities".into(), p!("runtime", "model-modalities"));
            m.insert(
                "chat-tool-image-continuation".into(),
                p!("runtime", "chat-tool-image-continuation"),
            );
            m.insert(
                "compaction-context".into(),
                p!("runtime", "compaction-context"),
            );
            m.insert(
                "compaction-instruction".into(),
                p!("runtime", "compaction-instruction"),
            );
            m
        },
        tools: {
            let mut m = BTreeMap::new();
            m.insert("ask-user".into(), p!("tools", "ask-user"));
            m.insert("config-cli".into(), p!("tools", "config-cli"));
            m.insert("run-js".into(), p!("tools", "run-js"));
            m.insert("update-memory".into(), p!("tools", "update-memory"));
            m
        },
    }
}

fn asset(path: &str, text: &str) -> PromptAsset {
    let digest = Sha256::digest(text.as_bytes());
    PromptAsset {
        path: path.to_string(),
        text: text.to_string(),
        hash: format!("sha256:{digest:x}"),
    }
}

fn load_or_fallback(
    dir: &Path,
    filename: &str,
    fallback: PromptAsset,
) -> crate::error::Result<PromptAsset> {
    let path = dir.join(filename);
    if path.exists() {
        let text = std::fs::read_to_string(&path)?;
        let digest = Sha256::digest(text.as_bytes());
        Ok(PromptAsset {
            path: path.to_string_lossy().into_owned(),
            text,
            hash: format!("sha256:{digest:x}"),
        })
    } else {
        Ok(fallback)
    }
}

fn load_subdir_map(
    base: &Path,
    subdir: &str,
    mut map: BTreeMap<String, PromptAsset>,
) -> crate::error::Result<BTreeMap<String, PromptAsset>> {
    let dir = base.join(subdir);
    if dir.is_dir() {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if subdir == "agents" && super::is_project_instruction(&path) {
                    continue;
                }
                if path.extension().and_then(|e| e.to_str()) == Some("md") {
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        let text = std::fs::read_to_string(&path).map_err(|e| {
                            crate::error::Error::PromptRender(format!(
                                "failed to read {}: {e}",
                                path.display()
                            ))
                        })?;
                        let hash = format!("sha256:{:x}", Sha256::digest(text.as_bytes()));
                        map.insert(
                            stem.to_string(),
                            PromptAsset {
                                path: path.to_string_lossy().to_string(),
                                text,
                                hash,
                            },
                        );
                    }
                }
            }
        }
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::{PromptCatalog, builtin_prompt_catalog};

    #[test]
    fn built_in_prompt_prose_and_examples_use_english() {
        let catalog = builtin_prompt_catalog();
        let assets = std::iter::once(&catalog.system)
            .chain(catalog.blocks.values())
            .chain(catalog.agents.values())
            .chain(catalog.memory.values())
            .chain(catalog.runtime.values())
            .chain(catalog.tools.values());
        // Check shipped templates only. Rendered values and host overrides can use any language.
        for asset in assets {
            if let Some(letter) = asset
                .text
                .chars()
                .find(|c| c.is_alphabetic() && !c.is_ascii())
            {
                panic!(
                    "{} contains {letter:?}; write built-in prompts in English",
                    asset.path
                );
            }
        }
    }

    #[test]
    fn loads_required_sdk_core_prompt_assets() {
        let catalog = builtin_prompt_catalog();

        assert!(catalog.system.path.ends_with("system.md"));
        assert!(
            catalog.blocks["project-policy"]
                .path
                .ends_with("project-policy.md")
        );
        assert!(
            catalog.blocks["tool-guidance"]
                .path
                .ends_with("tool-guidance.md")
        );
        assert!(catalog.runtime["context"].path.ends_with("context.md"));
        assert!(catalog.memory["global"].path.ends_with("global.md"));
        assert!(catalog.memory["project"].path.ends_with("project.md"));
        assert!(!catalog.system.text.trim().is_empty());
        assert!(!catalog.blocks["project-policy"].text.trim().is_empty());
        assert!(!catalog.blocks["tool-guidance"].text.trim().is_empty());
        assert!(!catalog.memory["global"].text.trim().is_empty());
        assert!(!catalog.memory["project"].text.trim().is_empty());
        assert!(catalog.tools["run-js"].path.ends_with("run-js.md"));
        assert!(!catalog.tools["run-js"].text.trim().is_empty());
        assert!(
            catalog.runtime["compaction-context"]
                .text
                .contains("{{ checkpoint }}")
        );
        assert!(
            catalog.runtime["compaction-instruction"]
                .path
                .ends_with("compaction-instruction.md")
        );
        assert!(
            !catalog.runtime["compaction-instruction"]
                .text
                .trim()
                .is_empty()
        );
        assert!(catalog.system.hash.starts_with("sha256:"));
        assert!(catalog.memory["global"].hash.starts_with("sha256:"));
        assert!(catalog.memory["project"].hash.starts_with("sha256:"));
    }

    #[test]
    fn load_from_dir_uses_external_file_when_present() {
        let dir = tempfile::tempdir().unwrap();
        let custom_system = "<kuku_identity>Custom identity</kuku_identity>";
        std::fs::write(dir.path().join("system.md"), custom_system).unwrap();
        let agents = dir.path().join("agents");
        std::fs::create_dir(&agents).unwrap();
        std::fs::write(agents.join("AGENTS.md"), "Rules for editing presets.").unwrap();
        std::fs::write(agents.join("claude.md"), "A lowercase preset.").unwrap();
        let blocks = dir.path().join("blocks");
        std::fs::create_dir(&blocks).unwrap();
        std::fs::write(blocks.join("AGENTS.md"), "Template fragment.").unwrap();
        let runtime = dir.path().join("runtime");
        std::fs::create_dir(&runtime).unwrap();
        std::fs::write(
            runtime.join("compaction-context.md"),
            "Summary {{ checkpoint }}",
        )
        .unwrap();

        let catalog = PromptCatalog::load_from_dir(dir.path()).unwrap();
        assert!(!catalog.agents.contains_key("AGENTS"));
        assert_eq!(
            catalog.agents.contains_key("claude"),
            !agents.join("CLAUDE.md").is_file()
        );
        assert_eq!(catalog.blocks["AGENTS"].text, "Template fragment.");
        assert_eq!(catalog.system.text, custom_system);
        assert_eq!(
            catalog
                .render(
                    "runtime/compaction-context.md",
                    minijinja::context! { checkpoint => "kept" }
                )
                .unwrap(),
            "Summary kept"
        );
        assert_eq!(
            catalog.runtime["compaction-instruction"],
            builtin_prompt_catalog().runtime["compaction-instruction"]
        );
        assert!(
            catalog.blocks["project-policy"]
                .text
                .contains("<kuku_project_context>")
        );
    }
}
