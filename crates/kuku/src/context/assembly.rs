use crate::error::Result;

use super::message::CanonicalMessage;
use super::provenance::FileSource;

#[derive(Debug, Clone, PartialEq, Eq)]
/// Runtime environment facts passed into context assembly.
pub struct EnvironmentSource {
    pub workspace_path: String,
    pub platform: String,
    pub current_date: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// A project instruction file (AGENTS.md, CLAUDE.md) with its content and hash.
pub struct InstructionSource {
    pub path: String,
    pub kind: String,
    pub hash: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// A memory file with its content and content hash.
pub struct MemorySource {
    pub path: String,
    pub hash: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
/// Tool definition passed to the provider in the request.
pub struct ToolSchema {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

/// All sources needed to assemble a provider request context.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextInput {
    pub environment: EnvironmentSource,
    pub project_instructions: Vec<InstructionSource>,
    pub global_memory: Option<MemorySource>,
    pub project_memory: Option<MemorySource>,
    pub history: Vec<CanonicalMessage>,
    pub tools: Vec<ToolSchema>,
    /// Optional model metadata explicitly supplied by a custom prompt caller.
    pub models: Vec<crate::config::ModelInfo>,
    /// Optional rendered runtime blocks (agent catalog, notices, etc.).
    /// These go into the runtime_context wrapper in the current user turn.
    pub runtime_blocks: Option<String>,
    pub enable_memory: bool,
    pub agent_instructions: String,
}

#[derive(Debug, Clone, PartialEq)]
/// Assembled system prompt, prelude messages, history, and tool schemas ready for the provider.
pub struct ContextAssembly {
    pub system_prompt: String,
    /// Stable guidance, Agent identity, project instructions, and memory in Session order.
    pub prelude_messages: Vec<CanonicalMessage>,
    pub history: Vec<CanonicalMessage>,
    pub tools: Vec<ToolSchema>,
    pub prompt_asset_sources: Vec<FileSource>,
    pub project_instruction_sources: Vec<InstructionSource>,
    pub memory_sources: Vec<MemorySource>,
    /// Runtime context text injected into the current user turn (before human input).
    /// None if no runtime blocks are present.
    pub runtime_context: Option<String>,
}

/// Assemble a prelude in Session order without route-specific capabilities.
pub fn assemble_context(
    input: ContextInput,
    catalog: &crate::prompt::PromptCatalog,
) -> Result<ContextAssembly> {
    assemble_segment_context(input, catalog, agent_prompt_facts(None, false))
        .map(|(assembly, _)| assembly)
}

pub(crate) fn agent_prompt_facts(
    resolved: Option<&crate::provider::types::ResolvedProvider>,
    builtin_adapter: bool,
) -> minijinja::Value {
    use crate::config::ImageInputSupport;
    let image_input = resolved.map_or(ImageInputSupport::Unconfirmed, |route| {
        route.capabilities.image_input_support(builtin_adapter)
    });
    let declared_input = resolved
        .and_then(|route| route.capabilities.input_modalities.as_ref())
        .map(|entry| entry.value.as_slice());
    let declared_output = resolved
        .and_then(|route| route.capabilities.output_modalities.as_ref())
        .map(|entry| entry.value.as_slice());
    minijinja::context! {
        model => minijinja::context! {
            input_modalities => minijinja::value::Serde(declared_input),
            output_modalities => minijinja::value::Serde(declared_output),
        },
        image_input => minijinja::context! {
            supported => image_input == ImageInputSupport::Supported,
            status => minijinja::value::Serde(image_input),
            tool_images_as_user => image_input == ImageInputSupport::Supported
                && resolved.is_some_and(|route| route.kind == crate::provider::types::ProviderKind::OpenAiCompatible),
        },
        effective_input_modalities => minijinja::value::Serde(image_input.modalities()),
        output => minijinja::value::Serde(resolved.map(|route| route.output).unwrap_or_default()),
    }
}

pub(crate) fn render_modalities(modalities: Option<&[String]>) -> String {
    modalities.map_or_else(
        || "unknown".into(),
        |values| serde_json::json!(values).to_string(),
    )
}

#[derive(serde::Serialize)]
struct PromptModel<'a> {
    connection_text: String,
    model_text: String,
    #[serde(flatten)]
    info: &'a crate::config::ModelInfo,
    effective_input_modalities: &'static [&'static str],
    input_modalities_text: String,
    output_modalities_text: String,
    image_input_label: &'static str,
}

fn segment_facts(
    input: &ContextInput,
    catalog: &crate::prompt::PromptCatalog,
    renderer: &crate::prompt::PromptRenderer,
    agent: minijinja::Value,
) -> Result<minijinja::Value> {
    let tools: Vec<_> = input.tools.iter().map(|tool| tool.name.as_str()).collect();
    let models = (!input.models.is_empty() && tools.contains(&"delegate")).then(|| {
        input
            .models
            .iter()
            .map(|info| PromptModel {
                connection_text: serde_json::json!(info.connection).to_string(),
                model_text: serde_json::json!(info.model).to_string(),
                info,
                effective_input_modalities: info.image_input.modalities(),
                input_modalities_text: render_modalities(info.input_modalities.as_deref()),
                output_modalities_text: render_modalities(info.output_modalities.as_deref()),
                image_input_label: info.image_input.label(),
            })
            .collect::<Vec<_>>()
    });
    let project_instructions: Vec<_> = input
        .project_instructions
        .iter()
        .map(|source| source.content.as_str())
        .collect();
    let models_rendered = if models.is_some()
        && catalog
            .blocks
            .get("project-policy")
            .is_some_and(|asset| asset.text.contains("models_rendered"))
    {
        renderer
            .render(
                "blocks/models.md",
                minijinja::context! { models => minijinja::value::Serde(&models), agent => agent.clone(), tools => minijinja::value::Serde(&tools) },
            )?
            .trim_end()
            .to_owned()
    } else {
        String::new()
    };
    let project_instructions_rendered = if project_instructions.is_empty() {
        "No project instructions found.".to_owned()
    } else {
        project_instructions.join("\n\n")
    };
    Ok(minijinja::context! {
        agent => agent,
        tools => minijinja::value::Serde(&tools),
        models => minijinja::value::Serde(&models),
        workspace_root => &input.environment.workspace_path,
        platform => &input.environment.platform,
        current_date => &input.environment.current_date,
        project_instructions => minijinja::value::Serde(&project_instructions),
        project_instructions_rendered => project_instructions_rendered,
        models_rendered => models_rendered,
        memory_enabled => input.enable_memory,
    })
}

pub(crate) fn assemble_segment_context(
    input: ContextInput,
    catalog: &crate::prompt::PromptCatalog,
    agent: minijinja::Value,
) -> Result<(ContextAssembly, usize)> {
    let renderer = catalog.renderer();
    let facts = segment_facts(&input, catalog, &renderer, agent)?;
    let project_policy_text = renderer.render("blocks/project-policy.md", facts.clone())?;

    let has_tool = |name: &str| input.tools.iter().any(|tool| tool.name == name);
    let guidance = [
        ("tool-guidance", !input.tools.is_empty()),
        (
            "delegation",
            ["delegate", "send_message", "list_agents"]
                .iter()
                .any(|name| has_tool(name)),
        ),
        ("memory", input.enable_memory),
    ];
    let global_memory_text = input
        .global_memory
        .as_ref()
        .map(|s| s.content.clone())
        .unwrap_or_else(|| "No global memory.".to_string());
    let project_memory_text = input
        .project_memory
        .as_ref()
        .map(|s| s.content.clone())
        .unwrap_or_else(|| "No project memory.".to_string());

    let global_rendered = if input.enable_memory {
        renderer.render(
            "memory/global.md",
            minijinja::context! {
                memory_content => global_memory_text,
                ..facts.clone()
            },
        )?
    } else {
        String::new()
    };
    let project_rendered = if input.enable_memory {
        renderer.render(
            "memory/project.md",
            minijinja::context! {
                memory_content => project_memory_text,
                ..facts.clone()
            },
        )?
    } else {
        String::new()
    };

    let runtime_context = input
        .runtime_blocks
        .filter(|blocks| !blocks.is_empty())
        .map(|blocks| {
            renderer.render(
                "runtime/context.md",
                minijinja::context! {
                    runtime_blocks => blocks,
                    ..facts.clone()
                },
            )
        })
        .transpose()?;

    let mut prelude = Vec::new();
    let mut rendered_guidance = Vec::new();
    for (key, _) in guidance.iter().filter(|(_, selected)| *selected) {
        if let Some(asset) = catalog.blocks.get(*key) {
            let text = renderer.render(&format!("blocks/{key}.md"), facts.clone())?;
            if !text.trim().is_empty() {
                prelude.push(CanonicalMessage::user_text(text));
                rendered_guidance.push(asset);
            }
        }
    }
    let identity_slot = prelude.len();
    if !input.agent_instructions.is_empty() {
        prelude.push(CanonicalMessage::user_text(input.agent_instructions));
    }
    if !project_policy_text.is_empty() {
        prelude.push(CanonicalMessage::user_text(project_policy_text));
    }
    if !global_rendered.is_empty() {
        prelude.push(CanonicalMessage::user_text(global_rendered));
    }
    if !project_rendered.is_empty() {
        prelude.push(CanonicalMessage::user_text(project_rendered));
    }

    let mut prompt_asset_sources: Vec<FileSource> = vec![FileSource {
        path: catalog.system.path.clone(),
        hash: catalog.system.hash.clone(),
    }];
    for asset in catalog
        .blocks
        .get("project-policy")
        .into_iter()
        .chain(rendered_guidance)
    {
        prompt_asset_sources.push(FileSource {
            path: asset.path.clone(),
            hash: asset.hash.clone(),
        });
    }

    let mut memory_sources = Vec::new();
    if let Some(gm) = input.global_memory.clone() {
        memory_sources.push(gm);
    }
    if let Some(pm) = input.project_memory.clone() {
        memory_sources.push(pm);
    }

    Ok((
        ContextAssembly {
            system_prompt: renderer.render("system.md", facts)?,
            prelude_messages: prelude,
            history: input.history,
            tools: input.tools,
            prompt_asset_sources,
            project_instruction_sources: input.project_instructions,
            memory_sources,
            runtime_context,
        },
        identity_slot,
    ))
}

#[cfg(test)]
mod tests {
    use crate::context::{
        CanonicalMessage, ContextInput, EnvironmentSource, InstructionSource, MemorySource,
        MessageBlock, ToolSchema, assemble_context,
    };
    use crate::prompt::builtin_prompt_catalog;
    use serde_json::json;

    fn instruction(path: &str, kind: &str, hash: &str, content: &str) -> InstructionSource {
        InstructionSource {
            path: path.into(),
            kind: kind.into(),
            hash: hash.into(),
            content: content.into(),
        }
    }

    fn memory(path: &str, hash: &str, content: &str) -> MemorySource {
        MemorySource {
            path: path.into(),
            hash: hash.into(),
            content: content.into(),
        }
    }

    #[test]
    fn assembles_prelude_with_memory_enabled_and_no_memory_tool() {
        let assembly = assemble_context(
            ContextInput {
                environment: EnvironmentSource {
                    workspace_path: "/ws".into(),
                    platform: "linux".into(),
                    current_date: "2026-05-18".into(),
                },
                project_instructions: vec![instruction(
                    "/ws/AGENTS.md",
                    "agents",
                    "sha:a",
                    "instr",
                )],
                global_memory: Some(memory("mem.md", "sha:m", "mem")),
                project_memory: None,
                history: vec![CanonicalMessage::user_text("hello")],
                tools: vec![ToolSchema {
                    name: "read_file".into(),
                    description: "Read a file.".into(),
                    input_schema: json!({"type": "object"}),
                }],
                models: vec![],
                runtime_blocks: None,
                enable_memory: true,
                agent_instructions: String::new(),
            },
            &builtin_prompt_catalog(),
        )
        .unwrap();

        let prelude = assembly
            .prelude_messages
            .iter()
            .map(|message| match &message.blocks[..] {
                [MessageBlock::Text(text)] => text.as_str(),
                other => panic!("expected text, got {other:?}"),
            })
            .collect::<Vec<_>>();
        assert_eq!(5, prelude.len());
        assert!(prelude[0].contains("<kuku_tool_guidance>"));
        assert!(prelude[1].contains("<kuku_memory_guidance>"));
        assert!(prelude[2].contains("<kuku_project_context>"));
        assert!(prelude[2].contains("instr"));
        assert!(!prelude[2].contains("Current date:"));
        assert!(prelude[3].contains("<kuku_global_memory>"));
        assert!(prelude[3].contains("mem"));
        assert!(prelude[4].contains("<kuku_project_memory>"));
    }

    #[test]
    fn memory_disabled_skips_memory_layers() {
        let assembly = assemble_context(
            ContextInput {
                environment: EnvironmentSource {
                    workspace_path: "/ws".into(),
                    platform: "linux".into(),
                    current_date: "2026-05-18".into(),
                },
                project_instructions: vec![],
                global_memory: None,
                project_memory: None,
                history: vec![],
                tools: vec![],
                models: vec![],
                runtime_blocks: None,
                enable_memory: false,
                agent_instructions: String::new(),
            },
            &builtin_prompt_catalog(),
        )
        .unwrap();

        assert_eq!(assembly.prelude_messages.len(), 1);
    }

    #[test]
    fn identity_added_as_prelude_when_provided() {
        let assembly = assemble_context(
            ContextInput {
                environment: EnvironmentSource {
                    workspace_path: "/ws".into(),
                    platform: "linux".into(),
                    current_date: "2026-05-18".into(),
                },
                project_instructions: vec![],
                global_memory: None,
                project_memory: None,
                history: vec![],
                tools: vec![],
                models: vec![],
                runtime_blocks: None,
                enable_memory: false,
                agent_instructions: "<kuku_identity>code reviewer</kuku_identity>".into(),
            },
            &builtin_prompt_catalog(),
        )
        .unwrap();

        assert_eq!(assembly.prelude_messages.len(), 2);

        assert_eq!(
            assembly.prelude_messages[0],
            CanonicalMessage::user_text("<kuku_identity>code reviewer</kuku_identity>")
        );
    }

    #[test]
    fn runtime_context_is_separate_from_the_stable_prelude() {
        let assembly = assemble_context(
            ContextInput {
                environment: EnvironmentSource {
                    workspace_path: "/ws".into(),
                    platform: "linux".into(),
                    current_date: "2026-05-18".into(),
                },
                project_instructions: vec![],
                global_memory: None,
                project_memory: None,
                history: vec![],
                tools: vec![],
                models: vec![],
                runtime_blocks: Some(
                    "<kuku_agent_catalog><agent name=\"r\"/></kuku_agent_catalog>".into(),
                ),
                enable_memory: false,
                agent_instructions: String::new(),
            },
            &builtin_prompt_catalog(),
        )
        .unwrap();

        let rt = assembly
            .runtime_context
            .as_ref()
            .expect("runtime_context should be set");
        assert!(
            rt.contains("<kuku_agent_catalog>"),
            "catalog should be in runtime_context"
        );
        assert!(
            rt.contains("<kuku_runtime_context>"),
            "should wrap in runtime_context template"
        );

        assert_eq!(assembly.prelude_messages.len(), 1);
        assert!(matches!(
            &assembly.prelude_messages[0].blocks[..],
            [MessageBlock::Text(text)] if !text.contains("<kuku_agent_catalog>")
        ));
    }

    #[test]
    fn runtime_context_none_when_empty() {
        let assembly = assemble_context(
            ContextInput {
                environment: EnvironmentSource {
                    workspace_path: "/ws".into(),
                    platform: "linux".into(),
                    current_date: "2026-05-18".into(),
                },
                project_instructions: vec![],
                global_memory: None,
                project_memory: None,
                history: vec![],
                tools: vec![],
                models: vec![],
                runtime_blocks: None,
                enable_memory: false,
                agent_instructions: String::new(),
            },
            &builtin_prompt_catalog(),
        )
        .unwrap();
        assert!(assembly.runtime_context.is_none());
    }
}
