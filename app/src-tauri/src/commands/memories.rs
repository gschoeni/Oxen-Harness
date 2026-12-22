//! Scope discovery and mutations to a native session or the active project.
use std::path::PathBuf;
use std::sync::Arc;

use harness_store::{memories::Inbox, HistoryStore};
use serde::Deserialize;
use tauri::State;

use crate::state::AppState;

#[derive(Deserialize)]
pub(crate) struct Target {
    workspace: PathBuf,
    session: Option<String>,
}

async fn resolve(state: &AppState, target: Target) -> Result<(Arc<HistoryStore>, PathBuf), String> {
    let store = state.store()?;
    let root = match target.session {
        Some(id) => PathBuf::from(
            store
                .native_workspace(&id)
                .map_err(|e| format!("Opening memory project: {e}"))?,
        ),
        None => state.active_root().await,
    };
    if root != target.workspace || !root.is_absolute() {
        return Err("Project changed. Reopen Memories to review this project.".into());
    }
    Ok((store, root))
}

#[tauri::command]
pub(crate) async fn memory_inbox(
    state: State<'_, AppState>,
    target: Target,
    preview: bool,
) -> Result<Inbox, String> {
    let (store, root) = resolve(&state, target).await?;
    tokio::task::spawn_blocking(move || {
        let inbox = store
            .memory_inbox(&root)
            .map_err(|e| format!("Reading project memories: {e}"))?;
        Ok(if preview { inbox } else { inbox.notification() })
    })
    .await
    .map_err(|e| format!("Scanning project memories: {e}"))?
}

#[tauri::command]
pub(crate) async fn review_memories(
    state: State<'_, AppState>,
    target: Target,
    selected: Vec<String>,
    seen: Vec<String>,
    forget: Vec<String>,
) -> Result<(), String> {
    let (store, root) = resolve(&state, target).await?;
    tokio::task::spawn_blocking(move || {
        store
            .review_memories(&root, &selected, &seen, &forget)
            .map_err(|e| format!("Updating project memories: {e}"))
    })
    .await
    .map_err(|e| format!("Saving project memories: {e}"))?
}
