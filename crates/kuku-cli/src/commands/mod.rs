//! CLI subcommand implementations.

pub mod agents;
mod auth;
pub mod config;
mod context;
pub mod delete;
pub mod events;
pub mod list;
pub mod pending;
pub mod prompts;
pub mod run;
pub mod service;
pub mod show;
pub mod skills;

use crate::cli_args::{Command, ConnectionArgs};

/// The common exit contract for both command-line entrypoints.
pub type CliResult = Result<(), Box<dyn std::error::Error>>;

/// Return the documented process status for an unsuccessful CLI command.
pub fn exit_status(error: &(dyn std::error::Error + 'static)) -> i32 {
    error
        .downcast_ref::<run::RunOutcome>()
        .map_or(1, |outcome| outcome.exit_status())
}

/// Dispatch a script or local configuration command from either binary.
pub async fn dispatch(command: Command, target: &ConnectionArgs) -> CliResult {
    match command {
        #[cfg(feature = "ui-lab")]
        Command::Lab { record, replay } => {
            if let Some(path) = replay {
                kuku_tui::replay(&path)?;
            } else if let Some(path) = record {
                kuku_tui::record(
                    target.options().with_channel("kuku TUI"),
                    kuku_server::BUILD_VERSION,
                    &path,
                )
                .await?;
            }
            Ok(())
        }
        Command::Acp {
            allow_mcp,
            read_only,
        } => {
            require_local(target)?;
            let config = kuku::config::load_config(&config_path(target)?)?.resolve()?;
            let mut agent = kuku_acp::Agent::new(target.data_dir()?, config);
            if target.workspace.is_some() {
                agent.workspace = Some(target.workspace()?);
            }
            agent.allow_mcp = allow_mcp;
            if read_only {
                agent.permission_mode = kuku::permission::PermissionMode::ReadOnly;
            }
            kuku_acp::serve(
                agent,
                tokio::io::BufReader::new(tokio::io::stdin()),
                tokio::io::stdout(),
            )
            .await?;
            Ok(())
        }
        Command::Run(args) => run::run(args, target).await,
        Command::Reply(args) => run::reply(args, target).await,
        Command::Show(args) => show::run(args, target).await,
        Command::Events(args) => events::run(args, target).await,
        Command::List(args) => list::run(args, target).await,
        Command::Delete(args) => delete::run(args, target).await,
        Command::Pending(args) => pending::run(args, target).await,
        Command::Context(args) => context::run(args, target).await,
        Command::Config(args) => {
            require_local(target)?;
            config::run(args, target).await
        }
        Command::Auth(args) => {
            require_local(target)?;
            auth::run(args.command, target).await
        }
        Command::Prompts(args) => {
            require_local(target)?;
            prompts::run(args)
        }
        Command::Agents(args) => {
            require_local(target)?;
            agents::run(args, target)
        }
        Command::Skills(args) => {
            require_local(target)?;
            skills::run(args, target)
        }
        Command::Server(args) => service::standalone(args, target).await,
        Command::ManagedServer(args) => service::managed(args, target).await,
    }
}

fn require_local(target: &ConnectionArgs) -> CliResult {
    if target.remote.is_some() {
        return Err("run this command on the service host to inspect or change its files".into());
    }
    Ok(())
}

fn config_path(target: &ConnectionArgs) -> Result<std::path::PathBuf, kuku_client::Error> {
    target.config.clone().map_or_else(
        || target.data_dir().map(|home| home.join("config.toml")),
        Ok,
    )
}
