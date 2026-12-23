//! Per-turn working-tree checkpoints.
//!
//! This crate owns "what did the files look like before that turn, and put
//! them back". A checkpoint is a commit in a *shadow* git repository under
//! `~/.oxen-harness/snapshots/` whose work tree is the workspace: the
//! workspace's own `.git` (if it has one) and the user's staging area are
//! never touched, and a workspace that isn't a git repository works the same.
//! Each checkpoint is a ref named for the session and the turn it precedes
//! (`refs/checkpoints/<session>/<turn_seq>`), so no database is involved.
//!
//! Three properties shape the code:
//!
//! - **A capture never holds up a turn for long.** It gets a time budget; a
//!   capture that outruns it is reported as [`Capture::TooSlow`] and keeps
//!   running in the background *without* tagging a checkpoint, so its work
//!   (the shadow index) makes the next capture fast instead of being thrown
//!   away. Killing a slow capture would leave a large workspace unable to
//!   ever converge.
//! - **A restore is undoable.** The current files are committed first and
//!   that commit is handed back, so a rewind the user regrets is one call to
//!   [`CheckpointStore::restore_commit`] away.
//! - **Ignored files are out of scope.** The workspace's `.gitignore` is
//!   honored, so `node_modules`/`target` neither bloat the shadow repository
//!   nor get rolled back.
//!
//! Nested repositories are recorded as links, not contents: a rewind does not
//! reach inside a submodule or a checked-out worktree.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use serde::Serialize;
use tokio::process::Command;
use tokio::sync::Mutex as AsyncMutex;

/// How long a capture may hold up the turn that asked for it.
pub const CAPTURE_BUDGET: Duration = Duration::from_secs(10);

/// How long an over-budget capture may keep working in the background before
/// it is given up on.
const BACKGROUND_CEILING: Duration = Duration::from_secs(600);

/// A shadow `index.lock` older than this belongs to a process that died.
const STALE_LOCK: Duration = BACKGROUND_CEILING;

/// Why a checkpoint operation failed.
#[derive(Debug, thiserror::Error)]
pub enum CheckpointError {
    #[error("resolve the checkpoint directory: {0}")]
    Config(#[from] harness_config::ConfigError),
    #[error("{op}: {source}")]
    Io {
        op: String,
        #[source]
        source: std::io::Error,
    },
    #[error("git {command} failed: {stderr}")]
    Git { command: String, stderr: String },
    #[error("`{0}` is not a usable session id for a checkpoint")]
    InvalidSession(String),
    #[error("checkpoints are off for {0}: it is a home or root directory, too broad to snapshot")]
    UnsafeWorkspace(PathBuf),
    #[error("`{0}` is not a checkpoint of this workspace")]
    UnknownCommit(String),
    #[error("the checkpoint task stopped unexpectedly: {0}")]
    Task(String),
    #[error("the checkpoint lock table was poisoned by a panic")]
    LockPoisoned,
}

/// The files as they were just before a turn first changed them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Checkpoint {
    /// The seq of the user message that started the turn.
    pub turn_seq: i64,
    /// The shadow commit holding the files.
    pub commit: String,
}

/// How a capture ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Capture {
    Taken(Checkpoint),
    /// The capture outran its budget. No checkpoint exists for the turn; the
    /// work continues in the background so the next capture is quick.
    TooSlow,
}

/// What a restore does to one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// Edited since the checkpoint: its old contents come back.
    Revert,
    /// Created since the checkpoint: it is removed.
    Remove,
    /// Deleted since the checkpoint: it is recreated.
    Recreate,
}

/// One file a restore touches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileChange {
    pub path: String,
    pub kind: ChangeKind,
}

/// What restoring a checkpoint would do, for showing before doing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RestorePlan {
    pub checkpoint: Checkpoint,
    pub changes: Vec<FileChange>,
}

/// A finished restore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Restored {
    /// The files as they were just before the restore — pass to
    /// [`CheckpointStore::restore_commit`] to undo it.
    pub undo_commit: String,
    pub changes: Vec<FileChange>,
}

/// The checkpoints of one workspace.
#[derive(Debug, Clone)]
pub struct CheckpointStore {
    workspace: PathBuf,
    shadow: PathBuf,
    /// One writer at a time per shadow repository: git's index is a single
    /// file, and two chats in one project would otherwise race on its lock.
    lock: Arc<AsyncMutex<()>>,
}

impl CheckpointStore {
    /// The store for `workspace`, kept under `~/.oxen-harness/snapshots/`.
    /// Refuses a home or root directory: snapshotting one would copy far more
    /// than a project into the shadow repository.
    pub fn open(workspace: &Path) -> Result<Self, CheckpointError> {
        let is_home = dirs::home_dir().is_some_and(|home| same_dir(&home, workspace));
        if is_home || workspace.parent().is_none() {
            return Err(CheckpointError::UnsafeWorkspace(workspace.to_path_buf()));
        }
        let root = harness_config::paths::snapshots_dir()?;
        Self::at(workspace, &root.join(shadow_name(workspace)))
    }

    /// A store with an explicit shadow directory (tests, and callers that
    /// manage their own layout).
    pub fn at(workspace: &Path, shadow: &Path) -> Result<Self, CheckpointError> {
        Ok(Self {
            workspace: workspace.to_path_buf(),
            shadow: shadow.to_path_buf(),
            lock: lock_for(shadow)?,
        })
    }

    /// Record the workspace as the checkpoint for `session`'s turn
    /// `turn_seq`, waiting at most `budget`.
    pub async fn capture(
        &self,
        session: &str,
        turn_seq: i64,
        budget: Duration,
    ) -> Result<Capture, CheckpointError> {
        let ref_name = checkpoint_ref(session, turn_seq)?;
        let abandoned = Arc::new(AtomicBool::new(false));
        let mut task = tokio::spawn({
            let store = self.clone();
            let abandoned = abandoned.clone();
            let ref_name = ref_name.clone();
            async move {
                let _writer = store.lock.lock().await;
                let commit = store.commit_worktree("checkpoint before a turn").await?;
                // A snapshot that finished late may already include the
                // turn's edits, so it must not become the turn's checkpoint.
                if abandoned.load(Ordering::SeqCst) {
                    return Ok(None);
                }
                store.git(&["update-ref", &ref_name, &commit]).await?;
                Ok::<_, CheckpointError>(Some(commit))
            }
        });
        match tokio::time::timeout(budget, &mut task).await {
            Ok(joined) => {
                let commit = joined.map_err(|e| CheckpointError::Task(e.to_string()))??;
                Ok(match commit {
                    Some(commit) => Capture::Taken(Checkpoint { turn_seq, commit }),
                    None => Capture::TooSlow,
                })
            }
            Err(_) => {
                abandoned.store(true, Ordering::SeqCst);
                let store = self.clone();
                tokio::spawn(async move { store.finish_abandoned(task, &ref_name).await });
                Ok(Capture::TooSlow)
            }
        }
    }

    /// Let an over-budget capture finish priming the shadow index, then make
    /// sure it left no checkpoint behind.
    async fn finish_abandoned(
        &self,
        mut task: tokio::task::JoinHandle<Result<Option<String>, CheckpointError>>,
        ref_name: &str,
    ) {
        if tokio::time::timeout(BACKGROUND_CEILING, &mut task)
            .await
            .is_err()
        {
            task.abort();
            let _ = task.await;
            // The aborted git was killed mid-write and cannot clean up.
            self.remove_index_lock();
            tracing::warn!(
                workspace = %self.workspace.display(),
                "gave up on a workspace checkpoint that ran past the background ceiling"
            );
            return;
        }
        // The flag is checked just before the ref is written, so a capture
        // that crossed its deadline between the two may have tagged anyway.
        let _writer = self.lock.lock().await;
        if let Err(e) = self.delete_ref(ref_name).await {
            tracing::warn!("drop a late checkpoint: {e}");
        }
    }

    /// Every checkpoint of `session`, oldest turn first.
    pub async fn list(&self, session: &str) -> Result<Vec<Checkpoint>, CheckpointError> {
        let prefix = session_prefix(session)?;
        if !self.initialized() {
            return Ok(Vec::new());
        }
        let out = self
            .git(&["for-each-ref", "--format=%(refname) %(objectname)", &prefix])
            .await?;
        let mut checkpoints: Vec<Checkpoint> = out
            .lines()
            .filter_map(|line| {
                let (name, commit) = line.split_once(' ')?;
                let turn_seq = name.rsplit('/').next()?.parse().ok()?;
                Some(Checkpoint {
                    turn_seq,
                    commit: commit.to_string(),
                })
            })
            .collect();
        checkpoints.sort_by_key(|c| c.turn_seq);
        Ok(checkpoints)
    }

    /// The checkpoint a rewind to just before `turn_seq` restores: that
    /// turn's own, or — when it changed nothing — the next turn's that did.
    /// `None` when no turn from there on changed the workspace.
    pub async fn for_rewind(
        &self,
        session: &str,
        turn_seq: i64,
    ) -> Result<Option<Checkpoint>, CheckpointError> {
        Ok(self
            .list(session)
            .await?
            .into_iter()
            .find(|c| c.turn_seq >= turn_seq))
    }

    /// What rewinding `session` to just before `turn_seq` would do to the
    /// files. `None` when there is nothing to restore.
    pub async fn plan_rewind(
        &self,
        session: &str,
        turn_seq: i64,
    ) -> Result<Option<RestorePlan>, CheckpointError> {
        let Some(checkpoint) = self.for_rewind(session, turn_seq).await? else {
            return Ok(None);
        };
        let _writer = self.lock.lock().await;
        self.stage_worktree().await?;
        let changes = self
            .changes(&["diff", "--cached", &checkpoint.commit])
            .await?;
        Ok(Some(RestorePlan {
            checkpoint,
            changes,
        }))
    }

    /// Put the files back as they were just before `session`'s turn
    /// `turn_seq`. `None` when there is nothing to restore.
    pub async fn rewind(
        &self,
        session: &str,
        turn_seq: i64,
    ) -> Result<Option<Restored>, CheckpointError> {
        match self.for_rewind(session, turn_seq).await? {
            Some(checkpoint) => self.restore_commit(&checkpoint.commit).await.map(Some),
            None => Ok(None),
        }
    }

    /// Put the files back as they were at `commit` — a checkpoint, or the
    /// `undo_commit` of an earlier restore.
    pub async fn restore_commit(&self, commit: &str) -> Result<Restored, CheckpointError> {
        if !self.initialized() || !is_hash(commit) {
            return Err(CheckpointError::UnknownCommit(commit.to_string()));
        }
        let _writer = self.lock.lock().await;
        let verify = format!("{commit}^{{commit}}");
        if !self
            .run(&["rev-parse", "-q", "--verify", &verify])
            .await?
            .status
            .success()
        {
            return Err(CheckpointError::UnknownCommit(commit.to_string()));
        }
        let undo_commit = self.commit_worktree("files before a rewind").await?;
        let changes = self.changes(&["diff", commit, &undo_commit]).await?;
        // The index equals the work tree here (just committed), so this
        // rewrites exactly the files that differ and removes the ones the
        // checkpoint never had, leaving ignored files alone.
        self.git(&["read-tree", "-u", "--reset", commit]).await?;
        self.commit_index("files after a rewind").await?;
        Ok(Restored {
            undo_commit,
            changes,
        })
    }

    /// Give a fork of `from` the checkpoints of the turns it keeps (those
    /// with `turn_seq <= through`; all of them for `None`), so a rewind on
    /// the fork can still reach them.
    pub async fn copy_session(
        &self,
        from: &str,
        to: &str,
        through: Option<i64>,
    ) -> Result<(), CheckpointError> {
        let kept = self.list(from).await?;
        let _writer = self.lock.lock().await;
        for checkpoint in kept
            .iter()
            .filter(|c| through.is_none_or(|cut| c.turn_seq <= cut))
        {
            let ref_name = checkpoint_ref(to, checkpoint.turn_seq)?;
            self.git(&["update-ref", &ref_name, &checkpoint.commit])
                .await?;
        }
        Ok(())
    }

    /// Drop every checkpoint of `session` (its chat was deleted).
    pub async fn forget(&self, session: &str) -> Result<(), CheckpointError> {
        let checkpoints = self.list(session).await?;
        let _writer = self.lock.lock().await;
        for checkpoint in checkpoints {
            self.delete_ref(&checkpoint_ref(session, checkpoint.turn_seq)?)
                .await?;
        }
        Ok(())
    }

    /// Commit the workspace as it is now and return the commit — the general
    /// "save this state" behind checkpoints and pre-command snapshots.
    pub async fn snapshot(&self, message: &str) -> Result<String, CheckpointError> {
        let _writer = self.lock.lock().await;
        self.commit_worktree(message).await
    }

    fn initialized(&self) -> bool {
        self.shadow.join("HEAD").exists()
    }

    async fn stage_worktree(&self) -> Result<(), CheckpointError> {
        if !self.initialized() {
            std::fs::create_dir_all(&self.shadow).map_err(|source| CheckpointError::Io {
                op: format!("create {}", self.shadow.display()),
                source,
            })?;
            self.git(&["init", "-q"]).await?;
            // Written to the repository as well as passed on every call, so a
            // git command run here by anything else leaves it alone too.
            self.git(&["config", "gc.auto", "0"]).await?;
            self.git(&["config", "maintenance.auto", "false"]).await?;
        }
        self.clear_stale_index_lock();
        // One unreadable file must not cost the workspace its checkpoints, so
        // staging carries on past it. A failure that matters (a locked index)
        // fails the commit that follows.
        let staged = self.run(&["add", "-A", "--ignore-errors"]).await?;
        if !staged.status.success() {
            tracing::warn!(
                workspace = %self.workspace.display(),
                "some files could not be checkpointed: {}",
                String::from_utf8_lossy(&staged.stderr).trim()
            );
        }
        Ok(())
    }

    async fn commit_worktree(&self, message: &str) -> Result<String, CheckpointError> {
        self.stage_worktree().await?;
        self.commit_index(message).await
    }

    /// Commit the shadow index, reusing the head commit when nothing changed.
    async fn commit_index(&self, message: &str) -> Result<String, CheckpointError> {
        let has_head = self
            .run(&["rev-parse", "-q", "--verify", "HEAD"])
            .await?
            .status
            .success();
        let unchanged = has_head
            && self
                .run(&["diff", "--cached", "--quiet", "HEAD"])
                .await?
                .status
                .success();
        if !unchanged {
            self.git(&[
                "commit",
                "-q",
                "--no-verify",
                "--allow-empty",
                "-m",
                message,
            ])
            .await?;
        }
        self.git(&["rev-parse", "HEAD"]).await
    }

    /// The file changes a `git diff` between "what a restore brings back"
    /// and "what is there now" reports, named for what the restore does.
    async fn changes(&self, diff: &[&str]) -> Result<Vec<FileChange>, CheckpointError> {
        let mut args = diff.to_vec();
        args.extend(["--name-status", "--no-renames", "-z"]);
        let out = self.git(&args).await?;
        let mut fields = out.split('\0');
        let mut changes = Vec::new();
        while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
            let kind = match status {
                "A" => ChangeKind::Remove,
                "D" => ChangeKind::Recreate,
                _ => ChangeKind::Revert,
            };
            changes.push(FileChange {
                path: path.to_string(),
                kind,
            });
        }
        Ok(changes)
    }

    async fn delete_ref(&self, ref_name: &str) -> Result<(), CheckpointError> {
        let exists = self
            .run(&["rev-parse", "-q", "--verify", ref_name])
            .await?
            .status
            .success();
        if exists {
            self.git(&["update-ref", "-d", ref_name]).await?;
        }
        Ok(())
    }

    fn index_lock(&self) -> PathBuf {
        self.shadow.join("index.lock")
    }

    fn remove_index_lock(&self) {
        if let Err(e) = std::fs::remove_file(self.index_lock()) {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!("remove a leftover checkpoint index lock: {e}");
            }
        }
    }

    /// A harness that crashed mid-capture leaves git's index lock behind, and
    /// every later capture would fail on it. This process's own writers are
    /// serialized by `lock`, so an old lock file can only be such a leftover.
    fn clear_stale_index_lock(&self) {
        let age = std::fs::metadata(self.index_lock())
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| SystemTime::now().duration_since(modified).ok());
        if age.is_some_and(|age| age > STALE_LOCK) {
            self.remove_index_lock();
        }
    }

    async fn git(&self, args: &[&str]) -> Result<String, CheckpointError> {
        let output = self.run(args).await?;
        if !output.status.success() {
            return Err(CheckpointError::Git {
                command: args.first().copied().unwrap_or_default().to_string(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    async fn run(&self, args: &[&str]) -> Result<Output, CheckpointError> {
        Command::new("git")
            .arg("--git-dir")
            .arg(&self.shadow)
            .arg("--work-tree")
            .arg(&self.workspace)
            // The shadow repository answers to no one's configuration: no
            // hooks, no signing prompts, and an identity of its own. Nor does
            // it keep itself: a checkpoint is a commit per turn, so git's
            // auto-maintenance has nothing to win there and a full repack of
            // a large workspace to lose.
            .args([
                "-c",
                "user.name=oxen-harness",
                "-c",
                "user.email=harness@localhost",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.quotepath=false",
                "-c",
                "gc.auto=0",
                "-c",
                "maintenance.auto=false",
            ])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .current_dir(&self.workspace)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|source| CheckpointError::Io {
                op: "run git for a workspace checkpoint".to_string(),
                source,
            })
    }
}

/// One shadow repository per workspace, named after its sanitized absolute
/// path (the convention the project store uses for per-project state).
fn shadow_name(workspace: &Path) -> String {
    workspace
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

fn session_prefix(session: &str) -> Result<String, CheckpointError> {
    let usable = !session.is_empty()
        && session
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !usable {
        return Err(CheckpointError::InvalidSession(session.to_string()));
    }
    Ok(format!("refs/checkpoints/{session}/"))
}

fn checkpoint_ref(session: &str, turn_seq: i64) -> Result<String, CheckpointError> {
    Ok(format!("{}{turn_seq}", session_prefix(session)?))
}

fn is_hash(commit: &str) -> bool {
    (7..=64).contains(&commit.len()) && commit.chars().all(|c| c.is_ascii_hexdigit())
}

/// The process-wide writer lock for a shadow repository, shared by every
/// store opened on it.
fn lock_for(shadow: &Path) -> Result<Arc<AsyncMutex<()>>, CheckpointError> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<AsyncMutex<()>>>>> = OnceLock::new();
    let mut locks = LOCKS
        .get_or_init(Mutex::default)
        .lock()
        .map_err(|_| CheckpointError::LockPoisoned)?;
    Ok(locks.entry(shadow.to_path_buf()).or_default().clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _dirs: (tempfile::TempDir, tempfile::TempDir),
        workspace: PathBuf,
        store: CheckpointStore,
    }

    fn fixture() -> Fixture {
        let workspace = tempfile::tempdir().unwrap();
        let shadow = tempfile::tempdir().unwrap();
        let store = CheckpointStore::at(workspace.path(), &shadow.path().join("repo")).unwrap();
        Fixture {
            workspace: workspace.path().to_path_buf(),
            store,
            _dirs: (workspace, shadow),
        }
    }

    impl Fixture {
        fn write(&self, path: &str, body: &str) {
            let full = self.workspace.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, body).unwrap();
        }

        fn read(&self, path: &str) -> Option<String> {
            std::fs::read_to_string(self.workspace.join(path)).ok()
        }

        async fn capture(&self, session: &str, turn_seq: i64) -> Checkpoint {
            match self
                .store
                .capture(session, turn_seq, CAPTURE_BUDGET)
                .await
                .unwrap()
            {
                Capture::Taken(checkpoint) => checkpoint,
                Capture::TooSlow => panic!("capture ran out of budget"),
            }
        }
    }

    fn change(path: &str, kind: ChangeKind) -> FileChange {
        FileChange {
            path: path.to_string(),
            kind,
        }
    }

    #[tokio::test]
    async fn a_rewind_reverts_edits_removes_new_files_and_recreates_deleted_ones() {
        let fx = fixture();
        fx.write("edited.txt", "before");
        fx.write("deleted.txt", "still here");
        fx.capture("s1", 3).await;

        fx.write("edited.txt", "after");
        fx.write("src/new file.txt", "made by the turn");
        std::fs::remove_file(fx.workspace.join("deleted.txt")).unwrap();

        let plan = fx.store.plan_rewind("s1", 3).await.unwrap().unwrap();
        let expected = vec![
            change("deleted.txt", ChangeKind::Recreate),
            change("edited.txt", ChangeKind::Revert),
            change("src/new file.txt", ChangeKind::Remove),
        ];
        assert_eq!(plan.changes, expected);
        // Planning is a preview: nothing on disk moved.
        assert_eq!(fx.read("edited.txt").as_deref(), Some("after"));

        let restored = fx.store.rewind("s1", 3).await.unwrap().unwrap();
        assert_eq!(restored.changes, expected);
        assert_eq!(fx.read("edited.txt").as_deref(), Some("before"));
        assert_eq!(fx.read("deleted.txt").as_deref(), Some("still here"));
        assert_eq!(fx.read("src/new file.txt"), None);
        assert!(!fx.workspace.join("src").exists());
        // The workspace itself gained no repository.
        assert!(!fx.workspace.join(".git").exists());
    }

    #[tokio::test]
    async fn a_rewind_is_undone_by_restoring_its_undo_commit() {
        let fx = fixture();
        fx.write("a.txt", "one");
        fx.capture("s1", 1).await;
        fx.write("a.txt", "two");
        fx.write("b.txt", "kept work");

        let restored = fx.store.rewind("s1", 1).await.unwrap().unwrap();
        assert_eq!(fx.read("b.txt"), None);

        fx.store
            .restore_commit(&restored.undo_commit)
            .await
            .unwrap();
        assert_eq!(fx.read("a.txt").as_deref(), Some("two"));
        assert_eq!(fx.read("b.txt").as_deref(), Some("kept work"));
    }

    #[tokio::test]
    async fn a_turn_that_changed_nothing_rewinds_to_the_next_turn_that_did() {
        let fx = fixture();
        fx.write("a.txt", "one");
        // Turn 1 only read; turn 5 was the first to edit.
        fx.capture("s1", 5).await;
        fx.write("a.txt", "two");

        assert_eq!(
            fx.store
                .for_rewind("s1", 1)
                .await
                .unwrap()
                .unwrap()
                .turn_seq,
            5
        );
        fx.store.rewind("s1", 1).await.unwrap().unwrap();
        assert_eq!(fx.read("a.txt").as_deref(), Some("one"));
        // Nothing changed the files from turn 6 on, so there is nothing to do.
        assert_eq!(fx.store.rewind("s1", 6).await.unwrap(), None);
        assert_eq!(fx.store.plan_rewind("s1", 6).await.unwrap(), None);
    }

    #[tokio::test]
    async fn ignored_files_are_neither_stored_nor_rolled_back() {
        let fx = fixture();
        fx.write(".gitignore", "build/\n");
        fx.write("build/out.bin", "v1");
        fx.write("a.txt", "one");
        fx.capture("s1", 1).await;
        fx.write("build/out.bin", "v2");
        fx.write("a.txt", "two");

        let restored = fx.store.rewind("s1", 1).await.unwrap().unwrap();
        assert_eq!(restored.changes, vec![change("a.txt", ChangeKind::Revert)]);
        assert_eq!(fx.read("build/out.bin").as_deref(), Some("v2"));
    }

    #[tokio::test]
    async fn the_users_own_repository_and_staging_area_are_untouched() {
        let fx = fixture();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&fx.workspace)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).to_string()
        };
        git(&["init", "-q"]);
        fx.write("staged.txt", "staged");
        fx.write("unstaged.txt", "unstaged");
        git(&["add", "staged.txt"]);
        let before = git(&["status", "--porcelain"]);

        fx.capture("s1", 1).await;
        fx.write("unstaged.txt", "edited by the turn");
        fx.store.rewind("s1", 1).await.unwrap().unwrap();

        assert_eq!(git(&["status", "--porcelain"]), before);
        assert_eq!(fx.read("unstaged.txt").as_deref(), Some("unstaged"));
    }

    #[tokio::test]
    async fn checkpoints_are_per_session_and_a_fork_keeps_the_turns_it_copied() {
        let fx = fixture();
        fx.write("a.txt", "one");
        fx.capture("s1", 1).await;
        fx.write("a.txt", "two");
        fx.capture("s1", 4).await;
        assert_eq!(fx.store.list("other").await.unwrap(), Vec::new());

        fx.store.copy_session("s1", "fork", Some(2)).await.unwrap();
        let forked = fx.store.list("fork").await.unwrap();
        assert_eq!(forked.iter().map(|c| c.turn_seq).collect::<Vec<_>>(), [1]);

        fx.store.forget("s1").await.unwrap();
        assert_eq!(fx.store.list("s1").await.unwrap(), Vec::new());
        // The fork's copy outlives the original chat.
        fx.write("a.txt", "three");
        fx.store.rewind("fork", 1).await.unwrap().unwrap();
        assert_eq!(fx.read("a.txt").as_deref(), Some("one"));
    }

    #[tokio::test]
    async fn an_over_budget_capture_tags_nothing_but_still_primes_the_next_one() {
        let fx = fixture();
        fx.write("a.txt", "one");
        // Hold the writer lock so the capture cannot finish inside its budget.
        let writer = fx.store.lock.clone().lock_owned().await;
        let capture = fx
            .store
            .capture("s1", 1, Duration::from_millis(1))
            .await
            .unwrap();
        assert_eq!(capture, Capture::TooSlow);
        drop(writer);

        // The abandoned capture finishes in the background; a writer that
        // queues behind it sees its commit and no checkpoint for the turn.
        let head = fx.store.snapshot("after").await.unwrap();
        let _settled = fx.store.lock.lock().await;
        assert!(is_hash(&head));
        assert_eq!(fx.store.list("s1").await.unwrap(), Vec::new());
    }

    #[tokio::test]
    async fn a_commit_from_elsewhere_or_a_malformed_one_is_refused() {
        let fx = fixture();
        fx.write("a.txt", "one");
        fx.capture("s1", 1).await;
        for bogus in ["HEAD", "--help", "0123456789abcdef0123456789abcdef01234567"] {
            assert!(matches!(
                fx.store.restore_commit(bogus).await,
                Err(CheckpointError::UnknownCommit(_))
            ));
        }
        assert!(matches!(
            fx.store.capture("../escape", 1, CAPTURE_BUDGET).await,
            Err(CheckpointError::InvalidSession(_))
        ));
    }

    #[test]
    fn a_home_or_root_workspace_is_refused() {
        assert!(matches!(
            CheckpointStore::open(Path::new("/")),
            Err(CheckpointError::UnsafeWorkspace(_))
        ));
        if let Some(home) = dirs::home_dir() {
            assert!(matches!(
                CheckpointStore::open(&home),
                Err(CheckpointError::UnsafeWorkspace(_))
            ));
        }
    }

    #[tokio::test]
    async fn the_shadow_repository_never_runs_its_own_maintenance() {
        let fx = fixture();
        fx.write("a.txt", "one");
        fx.capture("s1", 1).await;

        // The repository's own config carries both switches, so a git command
        // run there by anything else leaves it alone too.
        let shadow = fx.store.shadow.to_str().unwrap().to_string();
        let config = |key: &str| {
            let out = std::process::Command::new("git")
                .args(["--git-dir", &shadow, "config", "--get", key])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        assert_eq!(config("gc.auto"), "0");
        assert_eq!(config("maintenance.auto"), "false");

        // And every command the store runs passes both, so a shadow repository
        // created before the config was written is left alone as well.
        fx.store
            .git(&["config", "--unset", "gc.auto"])
            .await
            .unwrap();
        assert_eq!(
            fx.store.git(&["config", "--get", "gc.auto"]).await.unwrap(),
            "0"
        );
    }
}
