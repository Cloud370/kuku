use kuku::agent::registry::AgentRegistry;
use kuku::prompt::builtin_prompt_catalog;

use crate::cli_args::{AgentsArgs, AgentsSubcommand, ConnectionArgs};
use crate::display::util::truncate;

fn build_registry(target: &ConnectionArgs) -> Result<AgentRegistry, Box<dyn std::error::Error>> {
    let workspace = target.workspace()?;
    let config_path = super::config_path(target)?;
    let discovery_config = kuku::config::load_config(&config_path)
        .ok()
        .and_then(|f| f.discovery)
        .unwrap_or_default();
    let registry = AgentRegistry::builder()
        .builtins(&builtin_prompt_catalog())?
        .build_with_discovery(&workspace, &discovery_config)?
        .build();
    Ok(registry)
}

pub fn run(args: AgentsArgs, target: &ConnectionArgs) -> Result<(), Box<dyn std::error::Error>> {
    let registry = build_registry(target)?;

    match args.cmd {
        None | Some(AgentsSubcommand::List) => {
            println!(
                "{:<16} {:<20} {:<12} {:<24} {:<12} DESCRIPTION",
                "NAME", "SOURCE", "CONNECTION", "MODEL", "TOOLS"
            );
            for def in registry.definitions() {
                println!(
                    "{:<16} {:<20} {:<12} {:<24} {:<12} {}",
                    def.name,
                    def.source.as_str(),
                    def.connection.as_deref().unwrap_or(""),
                    def.model.as_deref().unwrap_or(""),
                    def.tools.len(),
                    truncate(&def.description, 60),
                );
            }
        }
        Some(AgentsSubcommand::Show { name }) => {
            let def = registry.get(&name).ok_or_else(|| {
                format!("agent '{name}' not found. Use `kuku agents list` to see available contact cards.")
            })?;
            println!("contact card:");
            println!("name:            {}", def.name);
            println!("description:     {}", def.description);
            println!("source:          {}", def.source.as_str());
            if let (Some(connection), Some(model)) = (&def.connection, &def.model) {
                println!("connection:      {connection}");
                println!("model:           {model}");
            }
            println!("tools:           [{}]", def.tools.join(", "));
            if !def.metadata.is_null() {
                println!("metadata:        {}", def.metadata);
            }
            println!("hash:            {}", def.hash);
            if let Some(ref path) = def.source_path {
                println!("source_path:     {path}");
            }
            println!();
            println!("full instructions:");
            println!("{}", def.instructions);
        }
    }
    Ok(())
}
