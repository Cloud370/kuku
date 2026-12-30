use std::sync::Arc;

use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::Response;
use kuku::event::EventStore;
use kuku::session::{MessageRewind, SessionHistory};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Params, SessionTarget, events, journal_task, manager};
use crate::AppState;
use crate::error_mapping::{ApiError, Result};
use crate::run_manager::TurnLookup;
use crate::wire::history_entry_for_agent;

#[derive(Deserialize)]
pub(super) struct Query {
    workspace: std::path::PathBuf,
    agent: String,
    before: Option<u64>,
    limit: Option<usize>,
}

pub(super) async fn history(
    State(state): State<Arc<AppState>>,
    AxumPath((id, rewind_event_id)): AxumPath<(String, u64)>,
    Params(query): Params<Query>,
) -> Result<Response> {
    let target = SessionTarget::new(&state, &query.workspace, &id)?;
    target.require_exists()?;
    let limit = query.limit.unwrap_or(events::HISTORY_DEFAULT_LIMIT);
    events::validate_limit(limit)?;
    let manager = manager(&state).await;
    journal_task(move || {
        let head = EventStore::read_head(&target.path)?;
        let (history, turns) = manager.history(&target.path, head)?;
        let rewind = history
            .rewinds()
            .iter()
            .find(|item| item.event_id == rewind_event_id && item.agent == query.agent)
            .ok_or_else(|| {
                ApiError::new(
                    StatusCode::NOT_FOUND,
                    "rewind_group_not_found",
                    "rewind group not found for this Agent",
                )
            })?;
        let (entries, next_before) = group_page(&history, rewind, query.before, limit, &turns)?;
        let response = json!({"ok":true,"entries":entries,"next_before":next_before});
        events::history_response(&response)
    })
    .await
}

fn group_page(
    history: &SessionHistory,
    rewind: &MessageRewind,
    mut before: Option<u64>,
    limit: usize,
    turns: &TurnLookup,
) -> Result<(Vec<Value>, Option<u64>)> {
    let mut result = events::HistoryPage::new(limit);
    let mut oldest = None;
    let next_before = 'pages: loop {
        let (page, next) = history.rewind_page(rewind, before, events::READ_PAGE_SIZE)?;
        for event in page.iter().rev() {
            let Some(entry) = history_entry_for_agent(event, turns, &rewind.agent) else {
                continue;
            };
            if !result.push_entry(entry)? {
                break 'pages oldest;
            }
            oldest = Some(event.id);
        }
        before = next;
        if before.is_none() {
            break None;
        }
    };
    let (entries, _) = result.finish_older();
    Ok((entries, next_before))
}
