use std::collections::{BTreeMap, HashSet, VecDeque};

use tokio::sync::watch;

use crate::conversation::address::ConversationAddress;
use crate::error::{Error, Result};
use crate::event::{EventPayload, StoredEvent};
use crate::log::{BufferedLogWriter, runtime_log_path};
use crate::skill::session::{build_registry_snapshot_for_host, restore_turn_snapshot};

use super::batch::ToolBatch;
use super::helpers::{is_skill_tool, now_timestamp};
use super::lifecycle::RecordedBatch;
use super::types::{QueuedToolCall, ToolSummary, TurnSetup, TurnState, TurnWorker, WorkerPhase};

enum Preparation {
    Turn,
    Compaction,
}

impl TurnSetup {
    pub(crate) async fn start_turn(
        self,
        execution: u64,
        turn: u64,
        stop: &watch::Receiver<Option<crate::StopSource>>,
    ) -> Result<TurnWorker> {
        let (pending, queue) = self
            .prepare_context(execution, turn, Preparation::Turn, stop)
            .await?;
        Ok(TurnWorker {
            batch: ToolBatch::new(&pending, queue),
            work: pending,
            phase: WorkerPhase::Ready,
        })
    }

    pub(crate) async fn compact_context(
        self,
        execution: u64,
        turn: u64,
        closed_turn: bool,
        stop: &watch::Receiver<Option<crate::StopSource>>,
    ) -> Result<()> {
        let (mut pending, _) = self
            .prepare_context(execution, turn, Preparation::Compaction, stop)
            .await?;
        super::provider::compact_context(&mut pending, closed_turn).await
    }

    async fn prepare_context(
        self,
        execution: u64,
        turn: u64,
        preparation: Preparation,
        stop: &watch::Receiver<Option<crate::StopSource>>,
    ) -> Result<(Box<TurnState>, VecDeque<QueuedToolCall>)> {
        let TurnSetup {
            session,
            conversation,
            config,
            workspace,
            selection,
            mut resolved,
            input_sources,
            input_skills,
            feedback_before_wait,
            resume_input_turn,
            resume_turn,
        } = self;
        let address = conversation.as_str();
        session.require_execution(address, execution)?;
        let events_path = session.events_path().to_owned();
        let existing_events = session.read_agent_events(address)?;
        let recorded = || RecordedBatch::read(&existing_events, &events_path, &conversation, turn);
        let queue = match preparation {
            Preparation::Turn if resume_turn => recorded()?.resume(&conversation, turn)?,
            Preparation::Compaction if recorded()?.has_open_calls() => {
                return Err(Error::InvalidArgument(
                    "this Agent has work that must settle before compaction".into(),
                ));
            }
            _ => VecDeque::new(),
        };
        // A submitted batch can resume before the next model Step. Restore the
        // same descriptions before checking its reviewed definition digests.
        if queue
            .iter()
            .any(|call| matches!(call.tool_call.name.as_str(), "run_command" | "run_js"))
            && resolved
                .registry
                .iter()
                .any(|tool| tool.name == "run_command")
            && let Some(catalog) =
                crate::context::runtime::read_frozen_catalog(&events_path, address)?
        {
            session
                .inner
                .options
                .bind_config_cli(&mut resolved.registry, &catalog)?;
        }
        let kuku_home = session.inner.options.data_dir.clone();
        let session_id = session.id().to_owned();
        let context_cursor = match session.inner.take_recent_context(address, turn) {
            Some(cursor) if matches!(preparation, Preparation::Turn) && !resume_turn => {
                cursor.revalidate(&events_path, address)?
            }
            _ => None,
        };
        let logs_config = config.logs();
        let runtime_log_path =
            runtime_log_path(&kuku_home, &super::helpers::current_date_string())?;
        maybe_prune_logs_on_startup(&kuku_home, &logs_config, &runtime_log_path);
        let runtime_log_writer = BufferedLogWriter::new(&runtime_log_path).with_post_flush_every(
            32,
            Box::new({
                let kuku_home = kuku_home.clone();
                let active_path = runtime_log_path.clone();
                move || {
                    let _ = crate::log::prune_logs(
                        &kuku_home,
                        &logs_config,
                        std::time::SystemTime::now(),
                        crate::log::PruneOptions::default().with_active_path(active_path.clone()),
                    );
                    Ok(())
                }
            }),
        );

        let (admitted_tool_call_ids, tools) = resumed_tools(&existing_events, turn, &conversation);
        let (cumulative, thinking_duration_ms) = if resume_turn {
            session.resumed_usage(address, turn)?
        } else {
            Default::default()
        };
        let mut pending = Box::new(TurnState {
            context_cursor,
            failed_compaction: None,
            session_id,
            session,
            execution,
            selection,
            input_sources,
            source_fingerprint: Default::default(),
            input_skills,
            resume_input_turn,
            events_path,
            kuku_home,
            workspace,
            turn,
            request_num: resumed_request_num(&existing_events, turn, &conversation),
            cumulative,
            unsettled_usage: None,
            resolved,
            admitted_tool_call_ids,
            feedback_before_wait,
            config,
            skill_registry: None,
            skill_catalog_id: None,
            bundled_skill_verified: false,
            stop: stop.clone(),
            model_request_count: resumed_model_request_count(&existing_events, turn, &conversation),
            tools,
            thinking_duration_ms,
            runtime_log_writer,
            tool_argument_retries: super::tool_response::resumed_tool_argument_retries(
                &existing_events,
                turn,
                address,
            ),
            conversation,
        });
        if matches!(preparation, Preparation::Turn) {
            pending
                .prepare_skills(&existing_events, stop, &queue)
                .await?;
        }
        Ok((pending, queue))
    }
}

impl TurnState {
    async fn prepare_skills(
        &mut self,
        events: &[StoredEvent],
        stop: &watch::Receiver<Option<crate::StopSource>>,
        queue: &VecDeque<QueuedToolCall>,
    ) -> Result<()> {
        if self.selection.no_skills {
            if !self.input_skills.is_empty() {
                return Err(Error::InvalidArgument(
                    "selected input skill cannot load while skills are disabled".into(),
                ));
            }
            return Ok(());
        }

        // Reuse a paused Turn's immutable catalog without consulting live packages.
        let address = self.conversation.as_str();
        let snapshot = restore_turn_snapshot(&self.events_path, events, address, self.turn)?;
        let (mut registry, catalog_id) = match snapshot {
            Some(snapshot) => (snapshot.registry, Some(snapshot.catalog_id)),
            None => (
                build_registry_snapshot_for_host(
                    &self.kuku_home,
                    &self.workspace,
                    &self.config.discovery,
                    &self.config.plugin,
                )?,
                None,
            ),
        };
        for name in &self.input_skills {
            if registry.get(name).is_none() {
                return Err(Error::InvalidArgument(format!(
                    "selected input skill '{name}' was not found"
                )));
            }
        }

        let resumes_skill = queue.iter().any(|call| is_skill_tool(&call.tool_call.name));
        let needs_paths = resumes_skill
            || !self.input_skills.is_empty()
            || self
                .resolved
                .registry
                .iter()
                .any(|tool| is_skill_tool(&tool.name));
        // The built-in bundle is identified by its version. Its local extraction
        // path can change when the same journal is opened in a new data directory.
        let catalog_id = match catalog_id {
            Some(id) => id,
            None => self.session.persist_skill_catalog(
                address,
                self.execution,
                self.turn,
                now_timestamp()?,
                &registry,
            )?,
        };
        if needs_paths {
            registry
                .materialize_docs(&self.kuku_home, Some(stop))
                .await?;
        }
        self.skill_catalog_id = Some(catalog_id);
        self.skill_registry = Some(registry);
        Ok(())
    }
}

fn resumed_model_request_count(
    events: &[StoredEvent],
    turn: u64,
    conversation: &ConversationAddress,
) -> u64 {
    let mut request_ids = std::collections::BTreeSet::new();
    for event in events {
        match &event.payload {
            EventPayload::ModelResponse {
                conversation: event_conversation,
                turn: event_turn,
                request_id,
                ..
            }
            | EventPayload::ModelError {
                conversation: event_conversation,
                turn: event_turn,
                request_id,
                ..
            } if *event_turn == turn && event_conversation == conversation.as_str() => {
                request_ids.insert(request_id.as_str());
            }
            EventPayload::Unknown(value)
                if matches!(
                    value["kind"].as_str(),
                    Some("runtime.compaction_started" | "runtime.model_rejected")
                ) && value["agent"] == conversation.as_str()
                    && value["turn"] == turn =>
            {
                if let Some(id) = value["request_id"].as_str() {
                    request_ids.insert(id);
                }
            }
            _ => {}
        }
    }
    request_ids.len() as u64
}

fn resumed_tools(
    events: &[StoredEvent],
    turn: u64,
    conversation: &ConversationAddress,
) -> (HashSet<String>, ToolSummary) {
    let mut tool_call_ids = HashSet::new();
    let mut request_ids = HashSet::new();
    let mut calls = Vec::new();
    let mut results = BTreeMap::new();
    let mut denied = HashSet::new();
    for event in events {
        match &event.payload {
            EventPayload::ToolCall {
                turn: event_turn,
                conversation: owner,
                request_id,
                tool_call_id,
                tool,
                args,
                ..
            } if *event_turn == turn && owner == conversation.as_str() => {
                if tool_call_ids.insert(tool_call_id.clone()) {
                    calls.push((tool_call_id, crate::tool::registry::action(tool, args).0));
                    request_ids.insert(request_id.as_str());
                }
            }
            EventPayload::ToolResult {
                turn: event_turn,
                conversation: owner,
                tool_call_id,
                status,
                ..
            } if *event_turn == turn && owner == conversation.as_str() => {
                results.insert(tool_call_id, status);
            }
            EventPayload::PermissionDeny {
                turn: event_turn,
                tool_call_id,
                ..
            } if *event_turn == turn => {
                denied.insert(tool_call_id);
            }
            _ => {}
        }
    }
    let mut summary = ToolSummary {
        rounds: request_ids.len() as u64,
        ..Default::default()
    };
    // Preserve dispatch order even if parallel calls completed out of order.
    // Pending approval and undispatched batch calls are counted when they run.
    for (id, name) in calls {
        if let Some(status) = results.get(id) {
            summary.total_calls += 1;
            summary.errors += u64::from(*status == "error");
            summary.denied += u64::from(denied.contains(id));
            if !summary.names.iter().any(|seen| seen == name) {
                summary.names.push(name.to_owned());
            }
        }
    }
    (tool_call_ids, summary)
}

fn resumed_request_num(
    events: &[StoredEvent],
    turn: u64,
    conversation: &ConversationAddress,
) -> u64 {
    events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ModelResponse {
                conversation: event_conversation,
                turn: event_turn,
                request_id,
                ..
            }
            | EventPayload::ModelError {
                conversation: event_conversation,
                turn: event_turn,
                request_id,
                ..
            } if *event_turn == turn && event_conversation == conversation.as_str() => {
                Some(request_num_from_id(request_id))
            }
            EventPayload::Unknown(value)
                if value["kind"] == "runtime.model_rejected"
                    && value["agent"] == conversation.as_str()
                    && value["turn"] == turn =>
            {
                value["request_id"].as_str().map(request_num_from_id)
            }
            _ => None,
        })
        .max()
        .unwrap_or(0)
}

fn request_num_from_id(request_id: &str) -> u64 {
    request_id
        .strip_prefix("req_")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0)
}

fn maybe_prune_logs_on_startup(
    kuku_home: &std::path::Path,
    logs_config: &crate::config::LogsConfig,
    active_path: &std::path::Path,
) {
    static STARTUP_PRUNE_GATE: std::sync::OnceLock<std::sync::Mutex<crate::log::StartupPruneGate>> =
        std::sync::OnceLock::new();
    let gate = STARTUP_PRUNE_GATE.get_or_init(|| {
        std::sync::Mutex::new(crate::log::StartupPruneGate::new(
            std::time::Duration::from_secs(24 * 60 * 60),
        ))
    });
    let mut gate = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if !gate.should_prune(kuku_home, std::time::SystemTime::now()) {
        return;
    }
    let kuku_home = kuku_home.to_path_buf();
    let logs_config = logs_config.clone();
    let active_path = active_path.to_path_buf();
    std::thread::spawn(move || {
        let _ = crate::log::prune_logs(
            &kuku_home,
            &logs_config,
            std::time::SystemTime::now(),
            startup_prune_options(&active_path),
        );
    });
}

fn startup_prune_options(active_path: &std::path::Path) -> crate::log::PruneOptions {
    crate::log::PruneOptions::default().with_active_path(active_path.to_path_buf())
}

#[cfg(test)]
mod recovery_resume_tests;
#[cfg(test)]
mod startup_prune_tests;
