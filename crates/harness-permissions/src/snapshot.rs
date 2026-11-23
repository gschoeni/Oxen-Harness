//! Pre-command workspace snapshots.
//!
//! Before an approved *dangerous* command runs, the workspace is committed
//! into its shadow git repository under `~/.oxen-harness/snapshots/` — the
//! same repository that holds per-turn checkpoints (see `harness_checkpoint`,
//! which owns the git plumbing and serializes its writers). The workspace's
//! own `.git`, if any, is untouched. A wrong approval is then recoverable
//! with plain git tooling:
//!
//! ```text
//! git --git-dir ~/.oxen-harness/snapshots/<name> --work-tree <workspace> checkout <hash> -- .
//! ```
//!
//! Snapshots are best-effort by design: a failure is logged to the audit
//! trail, never a reason to block a command the user just approved. They also
//! respect the workspace's `.gitignore`, so `node_modules`/`target` don't
//! balloon the shadow repo.

use std::path::Path;

use harness_checkpoint::CheckpointStore;

/// Take a snapshot of `workspace`, returning the shadow commit hash.
pub(crate) async fn take(workspace: &Path) -> Result<String, String> {
    let store = CheckpointStore::open(workspace).map_err(|e| e.to_string())?;
    store
        .snapshot("snapshot before approved dangerous command")
        .await
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_commits_workspace_state_into_a_shadow_repo() {
        // A plain test driving its own runtime: the env guard is a std lock
        // and must not be held across an await.
        let _env = crate::testutil::env_guard();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("OXEN_HARNESS_DIR", home.path());
        let ws = tempfile::tempdir().unwrap();
        std::fs::write(ws.path().join("keep.txt"), "precious").unwrap();

        let hash = runtime.block_on(take(ws.path())).expect("snapshot");
        assert!(!hash.is_empty());
        // The workspace itself gained no .git.
        assert!(!ws.path().join(".git").exists());

        // A second snapshot after a change produces a new commit.
        std::fs::write(ws.path().join("keep.txt"), "changed").unwrap();
        let hash2 = runtime.block_on(take(ws.path())).expect("second snapshot");
        assert_ne!(hash, hash2);
        std::env::remove_var("OXEN_HARNESS_DIR");
    }
}
