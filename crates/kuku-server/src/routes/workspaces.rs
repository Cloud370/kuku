use std::collections::BTreeSet;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use kuku::permission::PermissionMode;
use serde::Deserialize;
use serde_json::{Value, json};

use super::Params;
use super::WorkspaceQuery;
use crate::AppState;
use crate::error_mapping::{ApiError, Result};

const COMPLETION_LIMIT: usize = 40;

pub(super) async fn permission(
    State(state): State<Arc<AppState>>,
    Params(query): Params<WorkspaceQuery>,
) -> Result<Json<Option<PermissionMode>>> {
    let workspace = resolve_workspace(&query.workspace)?;
    let manager = super::manager(&state).await;
    super::journal_task(move || {
        manager
            .workspace_permission(&state.kuku_home, &workspace)
            .map(Json)
    })
    .await
}

pub(super) async fn set_permission(
    State(state): State<Arc<AppState>>,
    Params(query): Params<WorkspaceQuery>,
    body: std::result::Result<Json<PermissionMode>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<PermissionMode>> {
    let Json(mode) = body.map_err(|error| ApiError::invalid(error.body_text()))?;
    let workspace = resolve_workspace(&query.workspace)?;
    let manager = super::manager(&state).await;
    super::journal_task(move || {
        manager.set_workspace_permission(&state.kuku_home, &workspace, mode)?;
        Ok(Json(mode))
    })
    .await
}

#[derive(Deserialize)]
pub(super) struct CompletionQuery {
    workspace: PathBuf,
    #[serde(default)]
    query: String,
}

pub(super) async fn list(State(state): State<Arc<AppState>>) -> Result<Json<Value>> {
    let permit = super::manager(&state).await.catalog_permit().await;
    super::journal_task(move || {
        let _permit = permit;
        let files = kuku::session::session_files(&state.kuku_home, None)?;
        // Resolve each directory once, then merge aliases of the same workspace.
        let paths: BTreeSet<_> = files.iter().map(|file| file.workspace()).collect();
        let mut workspaces: BTreeSet<_> = paths
            .into_iter()
            .filter_map(|path| resolve_workspace(path).ok())
            .collect();
        if let Ok(current) = kuku::session::current_workspace() {
            if current.to_str().is_some() {
                workspaces.insert(current);
            }
        }
        Ok(Json(json!({"ok":true,"workspaces":workspaces})))
    })
    .await
}

pub(super) async fn resolve(Params(query): Params<WorkspaceQuery>) -> Result<Json<Value>> {
    let workspace = resolve_workspace(&query.workspace)?;
    Ok(Json(json!({"ok":true,"workspace":workspace})))
}

pub(super) async fn files(
    State(state): State<Arc<AppState>>,
    Params(query): Params<CompletionQuery>,
) -> Result<Json<Value>> {
    let permit = super::manager(&state).await.catalog_permit().await;
    super::journal_task(move || {
        let _permit = permit;
        let workspace = resolve_workspace(&query.workspace)?;
        let paths =
            kuku::util::path::visible_workspace_paths(&workspace, &query.query, COMPLETION_LIMIT)?;
        Ok(Json(json!({"ok":true,"paths":paths})))
    })
    .await
}

pub(super) async fn skills(
    State(state): State<Arc<AppState>>,
    Params(query): Params<CompletionQuery>,
) -> Result<Json<Value>> {
    let permit = super::manager(&state).await.catalog_permit().await;
    super::journal_task(move || {
        let _permit = permit;
        let workspace = resolve_workspace(&query.workspace)?;
        let config = state.config.load();
        let registry = kuku::skill::build_registry_snapshot_for_host(
            &state.kuku_home,
            &workspace,
            &config.discovery,
            &config.plugin,
        )?;
        let query = kuku::util::search::Query::new(&query.query);
        // Match the picker's name-first ordering before cutting the page.
        // A description must never crowd out a matching Skill name.
        let mut hits = BTreeSet::new();
        for name in registry.names() {
            let key = if let Some(rank) = query.rank(name) {
                (false, rank)
            } else if let Some(rank) = registry
                .get(name)
                .and_then(|skill| query.rank(&skill.description))
            {
                (true, rank)
            } else {
                continue;
            };
            hits.insert((key, name));
            if query.is_empty() && hits.len() == COMPLETION_LIMIT {
                break; // Registry names are already sorted.
            }
            if hits.len() > COMPLETION_LIMIT {
                hits.pop_last();
            }
        }
        let skills = hits
            .into_iter()
            .filter_map(|(_, name)| registry.get(name))
            .map(|skill| json!({"name":skill.name,"description":skill.description}))
            .collect::<Vec<_>>();
        Ok(Json(json!({"ok":true,"skills":skills})))
    })
    .await
}

pub(super) fn resolve_workspace(path: &FsPath) -> Result<PathBuf> {
    if !path.is_absolute() {
        return Err(ApiError::invalid(
            "workspace must be an absolute server directory",
        ));
    }
    let resolved = path.canonicalize().map_err(|error| {
        ApiError::invalid(format!(
            "cannot resolve workspace '{}': {error}",
            path.display()
        ))
    })?;
    if !resolved.is_dir() || resolved.to_str().is_none() {
        return Err(ApiError::invalid(
            "workspace must be an existing UTF-8 server directory",
        ));
    }
    Ok(resolved)
}
