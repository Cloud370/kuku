use std::sync::Arc;
use tokio::sync::watch;

use crate::event::{EventPayload, EventStore};
use crate::{Error, InputSource, Result};

use super::controls::command;
use super::driver::Work;
use super::record::{Command, ManualCompaction, Record, State};
use super::usage::{AgentUsage, UnfinishedSummary};
use super::{Activation, AgentStatus, Receipt, Session, ensure_open};

impl Session {
    /// Compact an idle or interrupted Agent's model context without submitting a user message.
    pub fn compact_command(&self, command_id: &str, address: &str) -> Result<Receipt> {
        let command = command(command_id, address, &("compact", address))?;
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        if let Some(receipt) = state.retry(command_id, &command.fingerprint)? {
            return Ok(receipt);
        }
        self.schedule_compaction(&mut state, address, command)?;
        Ok(state.commands[command_id].1.clone())
    }

    /// Restore the context before the latest active compaction while keeping all visible messages.
    pub fn restore_context_command(&self, command_id: &str, address: &str) -> Result<Receipt> {
        let command = command(command_id, address, &("restore_context", address))?;
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        if let Some(receipt) = state.retry(command_id, &command.fingerprint)? {
            return Ok(receipt);
        }
        let agent = state.agent(address)?;
        if agent.active_epoch.is_some() || agent.snapshot.status == AgentStatus::Waiting {
            return Err(Error::InvalidArgument(
                "restore context after this Agent's active work settles".into(),
            ));
        }
        let segment =
            crate::context::runtime::latest_checkpoint_segment(self.events_path(), address)?
                .ok_or_else(|| {
                    Error::InvalidArgument("this Agent has no active compaction to undo".into())
                })?;
        self.commit(
            &mut state,
            Record::CompactionReverted {
                command,
                address: address.into(),
                segment,
            },
        )?;
        Ok(state.commands[command_id].1.clone())
    }

    pub(super) fn schedule_compaction(
        &self,
        state: &mut State,
        address: &str,
        command: Command,
    ) -> Result<()> {
        let agent = state.agent(address)?;
        let status = agent.snapshot.status;
        if !matches!(status, AgentStatus::Idle | AgentStatus::Interrupted)
            || agent.active_epoch.is_some()
            || !agent.inbox.is_empty()
        {
            return Err(Error::InvalidArgument(
                "compact context after this Agent's pending work settles".into(),
            ));
        }
        let turn = agent.snapshot.turn.ok_or_else(|| {
            Error::InvalidArgument("this Agent has no completed conversation to compact".into())
        })?;
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| {
            Error::InvalidArgument("compacting a session requires a Tokio runtime".into())
        })?;
        let setup = self.turn_setup(address, agent.snapshot.config.clone())?;
        let epoch = self.commit(
            state,
            Record::CompactionRequested {
                command,
                address: address.into(),
                turn,
            },
        )?;
        self.spawn_worker(
            state,
            address,
            epoch,
            runtime,
            Work::Compaction(Box::new(setup), status, turn),
        )
    }

    async fn compaction_sources(&self, address: &str, epoch: u64) -> Result<Arc<[InputSource]>> {
        {
            let state = self.inner.state.lock().unwrap();
            let agent = self.executing_agent(&state, address, epoch)?;
            // An interrupted Turn may have admitted inputs whose message
            // records were never written. Use the same source as resume.
            if !agent.accepted.is_empty() {
                return Ok(super::boundary::input_sources(&agent.accepted));
            }
        }

        // Settlement clears accepted inputs. Resolve the visible branch
        // outside the Session lock, as a rewind can leave the Turn ID intact.
        let path = self.events_path().to_owned();
        let address = address.to_owned();
        tokio::task::spawn_blocking(move || {
            let ids = EventStore::latest_visible_batch(&path, &address)?.ok_or_else(|| {
                Error::InvalidArgument(
                    "there is no remaining conversation history to compact".into(),
                )
            })?;
            ids.into_iter()
                .map(
                    |id| match crate::context::runtime::read_indexed_event(&path, id)?.payload {
                        EventPayload::MessageUser {
                            conversation,
                            source,
                            ..
                        } if conversation == address => Ok(source),
                        _ => Err(Error::InvalidEventStream(format!(
                            "input event {id} does not belong to agent '{address}'"
                        ))),
                    },
                )
                .collect()
        })
        .await
        .map_err(std::io::Error::other)?
    }

    pub(super) async fn drive_compaction(
        &self,
        address: &str,
        epoch: u64,
        mut setup: crate::query::TurnSetup,
        status: AgentStatus,
        turn: u64,
        cancel: watch::Receiver<Option<crate::StopSource>>,
    ) -> Result<()> {
        let outcome = async {
            if cancel.borrow().is_some() {
                return Ok(());
            }
            setup.input_sources = self.compaction_sources(address, epoch).await?;
            setup
                .compact_context(epoch, turn, status == AgentStatus::Idle, &cancel)
                .await
        }
        .await;
        let mut state = self.inner.state.lock().unwrap();
        let agent = state.agent(address)?;
        if agent.active_epoch == Some(epoch) {
            let cancelled = cancel.borrow().is_some();
            let error = outcome
                .err()
                .filter(|_| !cancelled)
                .map(|error| error.to_string());
            let summary_end = if cancelled {
                UnfinishedSummary::Cancelled
            } else {
                UnfinishedSummary::Interrupted("Execution ended before compaction settled")
            };
            self.settle_open_summary(&mut state, address, summary_end)?;
            self.commit(
                &mut state,
                Record::CompactionSettled {
                    address: address.into(),
                    execution: epoch,
                    status,
                    cancelled,
                    error,
                },
            )?;
            state.agent_mut(address)?.active_epoch = None;
            if cancelled {
                self.resume_after_stop(&mut state, address)?;
            } else if !state.closing
                && state.agents[address]
                    .inbox
                    .iter()
                    .any(|entry| entry.input.activation == Activation::Wake)
            {
                self.schedule_locked(&mut state, address)?;
            }
        }
        Ok(())
    }
}

impl State {
    pub(super) fn compaction_requested(
        &mut self,
        event_id: u64,
        command: Command,
        address: String,
    ) -> Result<()> {
        self.remember_command(command, event_id, address.clone());
        let agent = self.agent_mut(&address)?;
        agent.manual_compaction = Some(ManualCompaction {
            execution: event_id,
            previous_status: agent.snapshot.status,
            finished: false,
        });
        agent.set_active_config(Some(agent.snapshot.config.clone()));
        agent.snapshot.execution_id = Some(event_id);
        agent.snapshot.status = AgentStatus::Running;
        agent.snapshot.last_error = None;
        agent.model_usage = AgentUsage::default();
        Ok(())
    }

    pub(super) fn compaction_settled(
        &mut self,
        address: &str,
        status: AgentStatus,
        error: Option<String>,
    ) -> Result<()> {
        let agent = self.agent_mut(address)?;
        agent.manual_compaction = None;
        if agent.snapshot.status == AgentStatus::Running {
            agent.snapshot.status = status;
        }
        agent.snapshot.execution_id = None;
        agent.snapshot.last_error = error;
        agent.set_active_config(None);
        agent.model_usage.settle(agent.snapshot.turn);
        Ok(())
    }
}
