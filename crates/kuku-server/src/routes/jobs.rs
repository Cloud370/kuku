use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use kuku::{JobPage, JobSnapshot, Session};
use serde::Deserialize;

use super::{AgentTarget, Params, SessionTarget, manager};
use crate::AppState;
use crate::error_mapping::{ApiError, Result};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct JobQuery {
    workspace: std::path::PathBuf,
    agent: Option<String>,
    before: Option<u64>,
}

pub(super) async fn list(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Params(query): Params<JobQuery>,
) -> Result<Json<JobPage>> {
    let target = SessionTarget::new(&state, &query.workspace, &id)?;
    target.require_exists()?;
    // The authenticated Session reader has the same scope as the Agent roster.
    // Lookups, output reads and cancellation always use the actual owner.
    let agent = query.agent.as_deref();
    let jobs = match manager(&state).await.open_session(&target.path) {
        Some(session) => session.jobs(agent, query.before)?,
        None => Session::read_jobs(&target.path, agent, query.before)?,
    };
    Ok(Json(jobs))
}

pub(super) async fn get(
    State(state): State<Arc<AppState>>,
    Path((id, job_id)): Path<(String, String)>,
    Params(query): Params<AgentTarget>,
) -> Result<Json<JobSnapshot>> {
    let target = SessionTarget::new(&state, &query.workspace, &id)?;
    target.require_exists()?;
    let job = match manager(&state).await.open_session(&target.path) {
        Some(session) => session.job(&query.agent, &job_id),
        None => Session::read_job(&target.path, &query.agent, &job_id),
    }?;
    Ok(Json(job))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CancelJob {
    workspace: std::path::PathBuf,
    agent: String,
    #[serde(default)]
    requester: kuku::StopRequester,
}

pub(super) async fn cancel(
    State(state): State<Arc<AppState>>,
    Path((id, job_id)): Path<(String, String)>,
    Params(query): Params<CancelJob>,
) -> Result<Json<JobSnapshot>> {
    let target = SessionTarget::new(&state, &query.workspace, &id)?;
    target.require_exists()?;
    let job = match manager(&state).await.open_session(&target.path) {
        Some(session) => {
            session
                .cancel_job(&query.agent, &job_id, query.requester)
                .await
        }
        None => Session::read_job(&target.path, &query.agent, &job_id),
    }?;
    if job.finished_at.is_none() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "job_not_active",
            "This server has no live worker available to cancel the Job",
        )
        .job(&query.agent, &job_id));
    }
    Ok(Json(job))
}
