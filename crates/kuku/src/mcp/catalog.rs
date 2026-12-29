//! A Session can share a connection with another Session that has a different
//! set of host tools. Apply the combined limit here, outside the connection.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};

use super::{Definition, MAX_TOOLS, Server, Tool};
use crate::adapter::{RegisteredTool, ToolSnapshot};
use crate::{Error, Result, ToolSpec};

pub(crate) struct Catalog {
    host: ToolSnapshot,
    servers: Vec<Server>,
    installed: Mutex<Installed>,
}

#[derive(Default)]
struct Installed {
    sources: Vec<Source>,
    tools: ToolSnapshot,
}

struct Source {
    definitions: Arc<[Definition]>,
    admitted: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct Registration {
    catalog: Weak<Catalog>,
    source: usize,
}

impl Registration {
    pub(crate) fn matches(&self, expected: &Arc<ToolSpec>) -> bool {
        self.catalog.upgrade().is_some_and(|catalog| {
            catalog.current().get(&expected.name).is_some_and(|tool| {
                tool.mcp
                    .as_ref()
                    .is_some_and(|active| active.source == self.source)
                    && tool.spec == *expected
            })
        })
    }
}

impl Catalog {
    pub(crate) fn open(servers: &[Server], host: &ToolSnapshot) -> Result<Option<Arc<Self>>> {
        if servers.is_empty() && !host.values().any(|tool| tool.spec.binding.is_some()) {
            return Ok(None);
        }
        let catalog = Arc::new(Self {
            host: Arc::clone(host),
            servers: servers.to_vec(),
            installed: Mutex::default(),
        });
        let initial = catalog.merge(&[])?;
        *catalog.installed.lock().unwrap() = initial;
        Ok(Some(catalog))
    }

    pub(crate) fn current(self: &Arc<Self>) -> ToolSnapshot {
        let mut installed = self.installed.lock().unwrap();
        if self
            .servers
            .iter()
            .zip(&installed.sources)
            .any(|(server, source)| !Arc::ptr_eq(&server.snapshot(), &source.definitions))
        {
            *installed = self
                .merge(&installed.sources)
                .expect("only initial registration is fallible");
        }
        Arc::clone(&installed.tools)
    }

    /// Rebind only the MCP tools selected in the original Turn. An empty
    /// selection also excludes servers first supplied on this open.
    pub(crate) fn restore(self: &Arc<Self>, selected: &BTreeMap<String, String>) -> ToolSnapshot {
        let mut tools = self.current();
        let keep = |tool: &RegisteredTool| {
            tool.spec.binding.is_none() || selected.get(&tool.spec.name) == Some(&tool.fingerprint)
        };
        if !tools.values().all(keep) {
            Arc::make_mut(&mut tools).retain(|_, tool| keep(tool));
        }
        tools
    }

    fn merge(self: &Arc<Self>, previous: &[Source]) -> Result<Installed> {
        let mut sources: Vec<_> = self
            .servers
            .iter()
            .map(|server| Source {
                definitions: server.snapshot(),
                admitted: 0,
            })
            .collect();
        let mut tools = Arc::clone(&self.host);
        // Keep unaffected sources ahead of growing ones regardless of registration
        // order. Install each revision in full or withdraw the whole source.
        let mut order: Vec<_> = (0..sources.len()).collect();
        if !previous.is_empty() {
            order.sort_by_key(|&index| {
                let old = &previous[index];
                let next = &sources[index].definitions;
                (
                    next.len() > old.admitted,
                    !Arc::ptr_eq(next, &old.definitions),
                )
            });
        }
        for index in order {
            let source = &mut sources[index];
            let definitions = &source.definitions;
            if definitions.is_empty() {
                continue;
            }
            if tools.len() + definitions.len() > MAX_TOOLS {
                if previous.is_empty() {
                    return Err(Error::InvalidArgument(
                        "at most 128 host tools are supported".into(),
                    ));
                }
                continue;
            }
            if let Some(duplicate) = definitions
                .iter()
                .find(|d| tools.contains_key(&d.spec.name))
            {
                if previous.is_empty() {
                    return Err(Error::InvalidArgument(format!(
                        "duplicate MCP tool '{}'",
                        duplicate.spec.name
                    )));
                }
                continue;
            }
            source.admitted = definitions.len();
            let tools = Arc::make_mut(&mut tools);
            for definition in definitions.iter() {
                let spec = &definition.spec;
                let registration = Registration {
                    catalog: Arc::downgrade(self),
                    source: index,
                };
                tools.insert(
                    spec.name.clone(),
                    RegisteredTool {
                        fingerprint: definition.fingerprint.clone(),
                        spec: Arc::clone(spec),
                        mcp: Some(registration.clone()),
                        adapter: Arc::new(Tool {
                            client: Arc::downgrade(&self.servers[index].0),
                            registration,
                            spec: Arc::clone(spec),
                        }),
                    },
                );
            }
        }
        Ok(Installed { sources, tools })
    }
}
