use kuku::execution::OutputReference;
use kuku::session::{AgentConfig, AgentStatus, Input, InputStatus, Receipt, Session};
use sha2::{Digest, Sha256};
use tokio::sync::OwnedSemaphorePermit;

use super::{CommandExecution, OpenSession, RunManager};
use crate::error_mapping::{ApiError, Result};
use crate::wire::{Command, CommandResult, SendTiming};

pub(crate) const INTERNAL_CREATE_PREFIX: &str = "http:agent:";

impl RunManager {
    pub(super) async fn execute_command(
        &self,
        open: &mut OpenSession,
        request: CommandExecution<'_>,
        mut reserved: Option<OwnedSemaphorePermit>,
    ) -> Result<CommandResult> {
        let CommandExecution {
            address,
            command_id,
            command,
            input,
            images,
            replay_only,
        } = request;
        let replayed = open.session.receipt(command_id)?.is_some();
        if replay_only && !replayed {
            return Err(ApiError::receipt_not_found());
        }
        if replayed
            && let Command::ReplyQuestion {
                request_id,
                text,
                channel,
            } = &command
        {
            // A lost response must not wake a later assignment or re-run a queued answer.
            let receipt = open
                .session
                .reply_question_receipt_with_channel(
                    command_id,
                    address,
                    request_id,
                    text,
                    channel.as_deref(),
                )?
                .ok_or_else(ApiError::receipt_not_found)?;
            let status = input_status(&open.session, &receipt);
            return Ok(CommandResult::new(receipt, true, status));
        }
        let original_message = match &command {
            Command::Send {
                original_message, ..
            } => *original_message,
            _ => None,
        };
        let original_input = input
            .as_ref()
            .map(|input| match original_message {
                Some(event_id) => {
                    open.session
                        .edited_input_receipt(input, command.values(), event_id)
                }
                None => open
                    .session
                    .input_receipt_with_values(input, command.values()),
            })
            .transpose()?
            .flatten();
        let needs_capacity = if let Some(receipt) = original_input {
            if replay_only || !open.session.input_retry_needs_capacity(&receipt)? {
                let status = input_status(&open.session, &receipt);
                return Ok(CommandResult::new(receipt, true, status));
            }
            true
        } else {
            !replayed && activating(&command, &open.session, address)
        };
        if needs_capacity && !open.reserve_wake(address, &mut reserved) {
            open.capacity.reserve(address, self.acquire_permit()?);
        }
        let stops_execution = matches!(command, Command::Cancel { .. } | Command::Interrupt { .. });
        // An active recipient can finish a delegation between the capacity check
        // and delivery (e.g. while saving images). Without a reservation, leave
        // any new wake for the monitor, even if the recipient is now idle.
        let queued = (!needs_capacity
            && matches!(
                command,
                Command::Send { .. } | Command::ReplyQuestion { .. }
            ))
        .then(|| open.session.with_deferred_input_wakes());
        let delivery = queued.as_ref().unwrap_or(&open.session);
        let result = match command {
            Command::Send {
                create,
                config_patch,
                create_agent_if_missing,
                values,
                ..
            } => {
                let input = input.expect("send has input");
                if replayed {
                    deliver(delivery, input, &values, original_message)
                } else {
                    send(
                        delivery,
                        input,
                        create.as_deref(),
                        config_patch.as_deref(),
                        create_agent_if_missing,
                        original_message,
                        (&values, &images),
                    )
                    .await
                }
            }
            Command::CreateAgent { config, title } => open
                .session
                .create_agent_with_title(command_id, address, *config, title),
            Command::RenameAgent { title } => {
                open.session.rename_agent(command_id, address, &title)
            }
            Command::Configure { config } => {
                open.session.configure_agent(command_id, address, *config)
            }
            Command::SetContextLimit { session, tokens } => open
                .session
                .set_context_limit(command_id, address, session, tokens),
            Command::Memory { action } => {
                open.session
                    .manage_memory(command_id, address, action)
                    .await
            }
            Command::ReplyQuestion {
                request_id,
                text,
                channel,
            } => delivery.reply_question_with_channel(
                command_id,
                address,
                &request_id,
                text,
                channel.as_deref(),
            ),
            Command::ReplyPermission { request_id, allow } => {
                open.session
                    .reply_permission(command_id, address, &request_id, allow)
            }
            Command::Withdraw { input_command_id } => {
                if !replayed
                    && let Some(source) = open.session.queued_source(address, &input_command_id)?
                    && !kuku_client::can_withdraw_input(&source)
                {
                    return Err(ApiError::invalid("this input cannot be withdrawn"));
                }
                let withdrawal =
                    open.session
                        .withdraw_input(command_id, address, &input_command_id)?;
                return Ok(CommandResult::new(
                    withdrawal.receipt,
                    replayed,
                    Some(withdrawal.status),
                ));
            }
            Command::ReplaceQueued {
                input_command_id,
                text,
                channel,
                image_markers,
            } => open.session.replace_queued_input(
                command_id,
                address,
                &input_command_id,
                kuku::session::QueuedEdit {
                    text: &text,
                    source: &kuku::InputSource::User,
                    channel: channel.as_deref(),
                    image_markers: &image_markers,
                },
            ),
            Command::RewindMessage {
                target_event_id,
                text,
                restore_files,
            } => {
                let (receipt, warnings) = open
                    .session
                    .rewind_message_command(
                        command_id,
                        address,
                        target_event_id,
                        text.as_deref(),
                        restore_files,
                    )
                    .await?;
                return Ok(CommandResult::new(receipt, replayed, None).with_warnings(warnings));
            }
            Command::Compact => open.session.compact_command(command_id, address),
            Command::HistoryJump {
                target_event_id,
                file_restore,
            } => {
                open.session
                    .jump_history_command(
                        command_id,
                        address,
                        target_event_id,
                        file_restore.as_deref(),
                    )
                    .await
            }
            Command::RestoreContext => open.session.restore_context_command(command_id, address),
            Command::Advance => open.session.advance_command(command_id, address),
            Command::ReviewJobCleanup { job_id } => open
                .session
                .review_job_cleanup(command_id, address, &job_id),
            Command::Cancel {
                execution_id,
                requester,
            } => {
                open.session
                    .cancel_execution(command_id, address, execution_id, requester)
                    .await
            }
            Command::Interrupt {
                execution_id,
                requester,
            } => {
                open.session
                    .interrupt_execution(command_id, address, execution_id, requester)
                    .await
            }
        };
        open.release_idle_permits();
        let receipt = match result {
            // The stop command can commit before cleanup fails. Report its
            // receipt, not an ambiguous submission failure. The agent snapshot
            // reports cleanup separately. Never use a receipt from a command
            // that existed before this attempt (e.g. a conflicting replay).
            Err(kuku::Error::InvalidEventStream(_) | kuku::Error::InterruptedOpenTool(_))
                if stops_execution && !replayed =>
            {
                match open.session.receipt(command_id)? {
                    Some(receipt) => receipt,
                    None => result?,
                }
            }
            _ => result?,
        };
        let status = input_status(&open.session, &receipt);
        Ok(CommandResult::new(receipt, replayed, status))
    }
}

pub(crate) fn input_status(session: &Session, receipt: &Receipt) -> Option<InputStatus> {
    session
        .input_status(&receipt.agent, &receipt.command_id)
        .ok()
}

fn activating(command: &Command, session: &Session, address: &str) -> bool {
    let agent = session.agent(address).ok();
    match command {
        Command::Send {
            original_message,
            timing,
            ..
        } => agent.as_ref().is_none_or(|agent| {
            agent.job_needing_review().is_none()
                && (matches!(agent.status, AgentStatus::Idle | AgentStatus::Stopped)
                    || agent.status == AgentStatus::Waiting
                        && agent.permission.is_none()
                        && matches!(timing, SendTiming::Steer)
                    || agent.status == AgentStatus::Interrupted
                        && (!agent.resume_blocked || original_message.is_some()))
        }),
        Command::ReplyPermission { request_id, .. } => agent.is_some_and(|agent| {
            agent.status == AgentStatus::Waiting
                && agent
                    .permission
                    .is_some_and(|request| request.id == *request_id)
        }),
        Command::ReplyQuestion { request_id, .. } => agent.is_some_and(|agent| {
            matches!(agent.status, AgentStatus::Waiting | AgentStatus::Idle)
                && agent.permission.is_none()
                && agent
                    .questions
                    .iter()
                    .any(|request| request.id == *request_id)
        }),
        Command::Advance | Command::ReviewJobCleanup { .. } => {
            session.advance_needs_capacity(address).unwrap_or(false)
        }
        Command::Compact => agent.is_some_and(|agent| {
            matches!(agent.status, AgentStatus::Idle | AgentStatus::Interrupted)
                && agent.pending_inputs == 0
        }),
        Command::CreateAgent { .. }
        | Command::RenameAgent { .. }
        | Command::Configure { .. }
        | Command::SetContextLimit { .. }
        | Command::Memory { .. }
        | Command::Withdraw { .. }
        | Command::ReplaceQueued { .. }
        | Command::RewindMessage { .. }
        | Command::HistoryJump { .. }
        | Command::RestoreContext
        | Command::Cancel { .. }
        | Command::Interrupt { .. } => false,
    }
}

async fn send(
    session: &Session,
    input: Input,
    create: Option<&AgentConfig>,
    patch: Option<&AgentConfig>,
    create_agent_if_missing: bool,
    original_message: Option<u64>,
    attachments: (&[OutputReference], &[Vec<u8>]),
) -> kuku::Result<Receipt> {
    let (values, images) = attachments;
    let address = input.target.clone();
    let current = session.agent(&address);
    let initial = create.cloned().or_else(|| {
        (create_agent_if_missing && current.is_err()).then(|| patch.cloned().unwrap_or_default())
    });
    if let Some(config) = initial {
        let internal_id = format!(
            "{INTERNAL_CREATE_PREFIX}{:x}",
            Sha256::digest(input.command_id.as_bytes())
        );
        session.create_agent(&internal_id, &address, config)?;
    }
    let current = session.agent(&address)?;
    let update = patch
        .filter(|_| create.is_none())
        .map(|patch| merge_config(current.config.clone(), patch.clone()));
    if !images.is_empty() {
        let selection = session
            .selection_for_config(&address, update.as_ref().unwrap_or(&current.config).clone())?;
        if !selection.image_input.modalities().contains(&"image") {
            return Err(kuku::Error::InvalidArgument("The selected model cannot receive images. Switch to a model with image input or remove the attachments.".into()));
        }
        for bytes in images {
            session.save_input_image(&address, bytes).await?;
        }
    }
    match update {
        Some(config) => session.send_configured_with_values(input, config, values),
        None => deliver(session, input, values, original_message),
    }
}

fn deliver(
    session: &Session,
    input: Input,
    values: &[OutputReference],
    original_message: Option<u64>,
) -> kuku::Result<Receipt> {
    match original_message {
        Some(event_id) => session.send_edited(input, values, event_id),
        None => session.send_with_values(input, values),
    }
}

fn merge_config(mut current: AgentConfig, update: AgentConfig) -> AgentConfig {
    if update.connection.is_some() && update.model.is_some() {
        if current.connection != update.connection || current.model != update.model {
            current.reasoning_effort = None;
            current.service_tier = None;
            current.output = None;
            current.max_output_tokens = None;
        }
        current.connection = update.connection;
        current.model = update.model;
    }
    if update.reasoning_effort.is_some() {
        current.reasoning_effort = update.reasoning_effort;
    }
    if update.output.is_some() {
        current.output = update.output;
    }
    if update.service_tier.is_some() {
        current.service_tier = update.service_tier;
    }
    if update.preset.is_some() {
        current.preset = update.preset;
    }
    if update.instructions.is_some() {
        current.instructions = update.instructions;
    }
    if update.workspace.is_some() {
        current.workspace = update.workspace;
    }
    if update.tools.is_some() {
        current.tools = update.tools;
    }
    if update.max_output_tokens.is_some() {
        current.max_output_tokens = update.max_output_tokens;
    }
    current.bootstrap_skill = update.bootstrap_skill;
    current.no_agents |= update.no_agents;
    current.no_skills |= update.no_skills;
    current
}
