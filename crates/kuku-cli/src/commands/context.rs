use std::num::NonZeroU32;

use kuku_client::{Action, Command, new_id};

use crate::cli_args::{ConnectionArgs, ContextArgs, ContextSubcommand};
use crate::commands::CliResult;

pub(super) async fn run(args: ContextArgs, options: &ConnectionArgs) -> CliResult {
    let session = args
        .session
        .as_deref()
        .ok_or("select a Session with --session ID")?;
    let new_limit = match &args.command {
        ContextSubcommand::Set { limit, .. } => Some(parse_limit(limit)?),
        ContextSubcommand::Show { .. } => None,
    };
    let connection = options.connect().await?;
    let address = match &args.agent {
        Some(address) => address.clone(),
        None => {
            let agents = connection
                .client
                .agents(&connection.workspace, session)
                .await?;
            agents
                .iter()
                .find(|agent| agent.address == "main")
                .or_else(|| agents.first())
                .ok_or("Session has no Agent to inspect")?
                .address
                .clone()
        }
    };
    let target = connection.target(session, &address);
    if let (Some(tokens), ContextSubcommand::Set { command_id: id, .. }) =
        (new_limit, &args.command)
    {
        connection
            .pending
            .submit(
                &connection.client,
                &Command {
                    target: target.clone(),
                    command_id: id.clone().unwrap_or_else(new_id),
                    recovery: None,
                    action: Action::SetContextLimit {
                        session: args.agent.is_none(),
                        tokens,
                    },
                },
            )
            .await?;
        if args.agent.is_some() {
            println!("Updated Agent {address}. Applies to the next new request.");
        } else {
            println!(
                "Updated the Session default. Applies to the next new request for inheriting Agents."
            );
        }
    }
    let snapshot = connection.client.snapshot(&target).await?;
    let Some(status) = snapshot.context else {
        if new_limit.is_some() {
            println!("The setting is saved. The current model route cannot be resolved.");
            return Ok(());
        }
        return Err("Cannot resolve context capacity for this Agent's model route".into());
    };
    if matches!(args.command, ContextSubcommand::Show { json: true }) {
        println!("{}", serde_json::to_string(&status)?);
        return Ok(());
    }
    let route_window = status
        .route_context_window_tokens
        .map(|window| window.to_string())
        .unwrap_or_else(|| "unknown".into());
    println!(
        "{address} · {}/{}",
        status.route.connection, status.route.model
    );
    println!(
        "Requested input limit: {} tokens",
        status.requested_limit_tokens
    );
    println!("Route context window: {route_window}");
    if let Some(limit) = status.route_max_input_tokens {
        println!("Route input ceiling: {limit} tokens");
    }
    println!(
        "Effective input limit: {} tokens",
        status.effective_input_limit_tokens
    );
    Ok(())
}

fn parse_limit(value: &str) -> Result<Option<NonZeroU32>, &'static str> {
    if value == "auto" {
        return Ok(None);
    }
    let (digits, factor) = match value.strip_suffix(['k', 'K']) {
        Some(digits) => (digits, 1000),
        None => (value, 1),
    };
    digits
        .parse::<u32>()
        .ok()
        .and_then(|count| count.checked_mul(factor))
        .and_then(NonZeroU32::new)
        .map(Some)
        .ok_or("context limit must be a positive token count (for example 384k) or auto")
}
