//! Rewinding a chat: back to just before an earlier message, on a fork, and
//! optionally with the project's files as they were then.
//!
//! The conversation half is a store fork (the original keeps every message).
//! The file half restores the workspace checkpoint the turn took before its
//! first edit (see `harness_checkpoint`). The files a restore replaces are
//! kept, and the outcome carries a token that brings them back.

use std::path::Path;

use harness_checkpoint::{ChangeKind, CheckpointStore, FileChange};
use harness_protocol::{
    RewindFileAction, RewindFileChange, RewindOutcome, RewindPlan, RewindPoint,
};

use crate::SessionService;

/// How much of a message a rewind point shows.
const PREVIEW_CHARS: usize = 120;

impl SessionService {
    /// The messages `session` can be rewound to just before, oldest first.
    pub fn rewind_points(&self, session: &str) -> Result<Vec<RewindPoint>, String> {
        let turns = self
            .store()?
            .user_turns(session)
            .map_err(|e| format!("list the messages of chat {session}: {e}"))?;
        Ok(turns
            .into_iter()
            .map(|(turn_seq, text)| RewindPoint {
                turn_seq,
                preview: harness_core::text::ellipsize(
                    &harness_core::text::collapse_ws(&text),
                    PREVIEW_CHARS,
                ),
            })
            .collect())
    }

    /// What rewinding `session` to just before `turn_seq` would do to the
    /// project's files.
    pub async fn rewind_plan(&self, session: &str, turn_seq: i64) -> Result<RewindPlan, String> {
        let Some(checkpoints) = checkpoints_for(&self.session_workspace(session)) else {
            return Ok(RewindPlan::default());
        };
        let plan = checkpoints
            .plan_rewind(session, turn_seq)
            .await
            .map_err(|e| format!("work out which files a rewind would change: {e}"))?;
        Ok(RewindPlan {
            changes: plan
                .map(|plan| wire_changes(plan.changes))
                .unwrap_or_default(),
        })
    }

    /// Rewind `session` to just before `turn_seq` and open the fork.
    ///
    /// Refused while the chat is mid-turn: the turn would keep editing the
    /// files a restore just put back. The files go first, so a failed restore
    /// leaves the user on the chat they were looking at.
    pub async fn rewind_session(
        &self,
        session: &str,
        turn_seq: i64,
        restore_files: bool,
    ) -> Result<RewindOutcome, String> {
        if self.cancels.lock().await.contains_key(session) {
            return Err("this chat is mid-turn — stop it before rewinding".to_string());
        }
        let store = self.store()?;
        let cut = store
            .rewind_cut(session, turn_seq)
            .map_err(|e| format!("find where to rewind chat {session}: {e}"))?;
        let checkpoints = checkpoints_for(&self.session_workspace(session));

        let restored = match (&checkpoints, restore_files) {
            (Some(checkpoints), true) => checkpoints
                .rewind(session, turn_seq)
                .await
                .map_err(|e| format!("restore the project's files: {e}"))?,
            _ => None,
        };
        let fork = store
            .fork_session(session, Some(cut))
            .map_err(|e| format!("fork chat {session} for the rewind: {e}"))?;
        if let Some(checkpoints) = &checkpoints {
            // The fork can still be rewound further without these, just not
            // with its files, so a failure here is reported and survived.
            if let Err(e) = checkpoints.copy_session(session, &fork, Some(cut)).await {
                tracing::warn!("carry checkpoints onto the rewound chat: {e}");
            }
        }
        let view = self.resume_session(&fork).await?;
        let (restored, undo_token) = match restored {
            Some(restored) => (wire_changes(restored.changes), Some(restored.undo_commit)),
            None => (Vec::new(), None),
        };
        Ok(RewindOutcome {
            view,
            restored,
            undo_token,
        })
    }

    /// Return the project's files to how they were before a rewind restored
    /// them; `session` is the chat the rewind opened.
    pub async fn undo_rewind_files(
        &self,
        session: &str,
        undo_token: &str,
    ) -> Result<Vec<RewindFileChange>, String> {
        if self.cancels.lock().await.contains_key(session) {
            return Err("this chat is mid-turn — stop it before undoing the rewind".to_string());
        }
        let checkpoints = checkpoints_for(&self.session_workspace(session))
            .ok_or_else(|| "this project takes no checkpoints".to_string())?;
        let restored = checkpoints
            .restore_commit(undo_token)
            .await
            .map_err(|e| format!("undo the file restore: {e}"))?;
        Ok(wire_changes(restored.changes))
    }

    /// Drop a deleted chat's checkpoints. Best-effort: they are unreachable
    /// without the chat either way.
    pub(crate) async fn forget_checkpoints(&self, session: &str, workspace: &Path) {
        if let Some(checkpoints) = checkpoints_for(workspace) {
            if let Err(e) = checkpoints.forget(session).await {
                tracing::warn!("drop the checkpoints of deleted chat {session}: {e}");
            }
        }
    }
}

/// The checkpoint store of a workspace, or `None` for one that can't have
/// checkpoints (a home or root directory).
fn checkpoints_for(workspace: &Path) -> Option<CheckpointStore> {
    CheckpointStore::open(workspace).ok()
}

fn wire_changes(changes: Vec<FileChange>) -> Vec<RewindFileChange> {
    changes
        .into_iter()
        .map(|change| RewindFileChange {
            path: change.path,
            action: match change.kind {
                ChangeKind::Revert => RewindFileAction::Revert,
                ChangeKind::Remove => RewindFileAction::Remove,
                ChangeKind::Recreate => RewindFileAction::Recreate,
            },
        })
        .collect()
}
