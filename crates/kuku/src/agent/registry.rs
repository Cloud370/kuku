use std::collections::BTreeMap;
use std::path::Path;

use crate::error::Result;
use crate::prompt::PromptCatalog;

use super::definition::{AgentDefinition, DefinitionSource};

#[derive(Debug, Clone)]
pub struct AgentRegistry {
    definitions: BTreeMap<String, AgentDefinition>,
    names: Vec<String>,
    hash: String,
}

impl AgentRegistry {
    pub fn builder() -> AgentRegistryBuilder {
        AgentRegistryBuilder::default()
    }

    pub fn get(&self, name: &str) -> Option<&AgentDefinition> {
        self.definitions.get(name)
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    pub fn definitions(&self) -> Vec<&AgentDefinition> {
        self.definitions.values().collect()
    }

    pub fn len(&self) -> usize {
        self.definitions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.definitions.is_empty()
    }

    pub fn hash(&self) -> &str {
        &self.hash
    }
}

#[derive(Default)]
pub struct AgentRegistryBuilder {
    definitions: BTreeMap<String, AgentDefinition>,
}

impl AgentRegistryBuilder {
    /// Load delegable presets, rejecting invalid tool declarations in custom Prompt catalogs.
    pub fn builtins(mut self, catalog: &PromptCatalog) -> Result<Self> {
        for (name, asset) in &catalog.agents {
            if name == "main" {
                continue; // main is not a delegable agent
            }
            self.add(super::loader::parse_definition(
                name,
                &asset.text,
                DefinitionSource::Builtin,
                &asset.path,
            )?);
        }
        Ok(self)
    }

    pub fn load_from_dir(mut self, dir: &Path, source: DefinitionSource) -> Result<Self> {
        let defs = super::loader::load_from_dir(dir, source)?;
        for def in defs {
            self.add(def);
        }
        Ok(self)
    }

    pub fn build_with_discovery(
        mut self,
        workspace: &Path,
        config: &crate::config::DiscoveryConfig,
    ) -> Result<Self> {
        let discovered = crate::discovery::discover(workspace, config);
        for entry in &discovered.agents {
            self = self.load_from_dir(&entry.path, entry.scope.into())?;
        }
        Ok(self)
    }

    fn add(&mut self, def: AgentDefinition) {
        self.definitions.insert(def.name.clone(), def);
    }

    pub fn build(self) -> AgentRegistry {
        let names = self.definitions.keys().cloned().collect();
        let hash = compute_registry_hash(&self.definitions);
        AgentRegistry {
            definitions: self.definitions,
            names,
            hash,
        }
    }
}

fn compute_registry_hash(defs: &BTreeMap<String, AgentDefinition>) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for (name, def) in defs {
        hasher.update(name.as_bytes());
        hasher.update(b"|");
        hasher.update(def.hash.as_bytes());
        hasher.update(b"\n");
    }
    format!("sha256:{:x}", hasher.finalize())
}
