//! Background shell tasks: long-running commands that outlive a single tool
//! call.
//!
//! A task is spawned in its own process group with its combined output
//! streamed to a log file on disk (complete) and into bounded in-memory
//! tails (what tool results show). The model interacts with tasks through
//! three tools sharing one [`BackgroundTasks`] registry:
//!
//! - `run_shell` with `is_background: true` starts a task and returns its id
//!   immediately; a *foreground* command that hits its timeout is converted
//!   to a background task instead of being killed, so a slow build or a dev
//!   server that "hangs" the shell is never lost work.
//! - [`TaskOutputTool`] reports a task's status plus the output produced
//!   since the last check (a moving cursor into the log file).
//! - [`KillTaskTool`] terminates a task's whole process group.
//!
//! Tasks live as long as the host process: children are killed when the
//! registry's handles drop, so a crashed or exited host doesn't strand
//! shells (grandchildren that re-parented themselves may survive — a dev
//! server managed by `harness-preview` has its own lifecycle for that).

use std::collections::HashMap;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use harness_core::bounded::BoundedText;
use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{watch, Mutex};

use crate::{CallContext, ToolError, TypedTool};

/// Tool name for [`TaskOutputTool`].
pub const TASK_OUTPUT_TOOL: &str = "task_output";
/// Tool name for [`KillTaskTool`].
pub const KILL_TASK_TOOL: &str = "kill_task";

/// The most of a task's log a single `task_output` call returns.
const TASK_OUTPUT_TAIL_CHARS: usize = 30_000;

/// The most simultaneously *running* tasks a timeout may auto-background
/// into. Past this, a timed-out foreground command is killed (the classic
/// behavior) instead of converted — auto-backgrounding exists to save slow
/// builds and accidentally-foregrounded servers, not to let runaway commands
/// accumulate without bound.
pub const MAX_AUTO_BACKGROUND_TASKS: usize = 8;

/// How a finished task ended.
#[derive(Debug, Clone, Copy)]
pub struct TaskExit {
    /// The exit code; `None` means it died on a signal (e.g. `kill_task`).
    pub code: Option<i32>,
    /// When it ended, so a finished task's elapsed time stops counting.
    pub at: Instant,
}

/// One live (or finished-but-unqueried) background task.
struct TaskEntry {
    command: String,
    log_path: PathBuf,
    /// Process-group leader (the task is spawned as its own group leader),
    /// so a kill reaches the whole tree. `None` where unsupported.
    pid: Option<i32>,
    /// Byte offset into the log file up to which `task_output` has reported.
    cursor: u64,
    /// Resolves once, to the exit status, when the process ends.
    done: watch::Receiver<Option<TaskExit>>,
    /// Set the instant the child is reaped — *before* `done` resolves (the
    /// pumps drain first). `kill` checks this so it never signals a process
    /// group whose leader pid the OS may already have recycled.
    reaped: Arc<std::sync::atomic::AtomicBool>,
    /// Bounded tails per stream, for foreground-completion formatting.
    stdout_tail: Arc<StdMutex<Option<BoundedText>>>,
    stderr_tail: Arc<StdMutex<Option<BoundedText>>>,
    /// Whether the model has already been told this task finished — set by
    /// [`BackgroundTasks::take_settled_unannounced`] and by any `task_output`
    /// that reported the exit, so the news is delivered exactly once.
    announced: bool,
    started: Instant,
    /// Whether `kill` was sent, so a signal death reads as a kill and not as
    /// a crash.
    killed: bool,
}

/// A background task that finished without anyone waiting on it — the unit
/// the host announces to the model.
#[derive(Debug, Clone)]
pub struct SettledTask {
    pub id: u64,
    pub command: String,
    pub exit: TaskExit,
}

/// One task as a host lists it: what is running, for how long, and how it
/// ended if it has.
#[derive(Debug, Clone, serde::Serialize)]
pub struct TaskSummary {
    pub id: u64,
    pub command: String,
    pub running: bool,
    /// The exit code once ended; `None` while running or when it died on a
    /// signal (a kill).
    pub exit_code: Option<i32>,
    pub killed: bool,
    pub elapsed_secs: u64,
    /// The last line of output so far, for a one-line readout.
    pub last_line: String,
}

/// The shared task registry: one per tool set (i.e. per session's registry),
/// shared by `run_shell`, `task_output`, and `kill_task`.
pub struct BackgroundTasks {
    log_dir: PathBuf,
    next_id: AtomicU64,
    tasks: Mutex<HashMap<u64, TaskEntry>>,
    /// The task a `run_shell` call is currently waiting on in the
    /// foreground, if any — the one whose output is worth showing live.
    /// Shared with the output pumps, which check it per chunk.
    foreground_shared: Arc<StdMutex<Option<u64>>>,
    /// Live output chunks of the foreground task, for a UI that wants to
    /// show a command's output as it happens. Lagging receivers just miss
    /// chunks; the log file and tails are the record.
    progress: tokio::sync::broadcast::Sender<crate::ToolProgress>,
    /// Where the middle of a truncated command's output goes so the model can
    /// still ask for it. Without this, everything past the cap is destroyed
    /// with the log file and the only recourse is re-running the command.
    overflow: Option<Arc<harness_compress::CcrStore>>,
    /// Bumped whenever the set of tasks or a task's state changes (a spawn,
    /// an exit, a kill), so a host can keep a list live without polling.
    changed: watch::Sender<u64>,
}

/// The most of one command's full output kept for retrieval. Past this the
/// spill itself would be the memory problem the cap exists to prevent.
const MAX_SPILL_BYTES: u64 = 2 * 1024 * 1024;

/// Progress chunks buffered for a slow UI before it starts missing some.
const PROGRESS_CHANNEL_CAPACITY: usize = 256;

impl BackgroundTasks {
    /// A registry writing task logs under `log_dir` (created on first spawn).
    pub fn new(log_dir: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            log_dir,
            next_id: AtomicU64::new(0),
            tasks: Mutex::new(HashMap::new()),
            foreground_shared: Arc::new(StdMutex::new(None)),
            progress: tokio::sync::broadcast::channel(PROGRESS_CHANNEL_CAPACITY).0,
            overflow: None,
            changed: watch::channel(0).0,
        })
    }

    /// The same registry, preserving truncated output in `store` so
    /// `retrieve_original` can serve it back.
    pub fn with_overflow(log_dir: PathBuf, store: Arc<harness_compress::CcrStore>) -> Arc<Self> {
        Arc::new(Self {
            log_dir,
            next_id: AtomicU64::new(0),
            tasks: Mutex::new(HashMap::new()),
            foreground_shared: Arc::new(StdMutex::new(None)),
            progress: tokio::sync::broadcast::channel(PROGRESS_CHANNEL_CAPACITY).0,
            overflow: Some(store),
            changed: watch::channel(0).0,
        })
    }

    /// Subscribe to the foreground task's live output.
    pub fn progress(&self) -> tokio::sync::broadcast::Receiver<crate::ToolProgress> {
        self.progress.subscribe()
    }

    /// Mark (or clear) the task a foreground `run_shell` is waiting on; only
    /// its output is broadcast as progress.
    pub fn set_foreground(&self, id: Option<u64>) {
        *self.foreground_shared.lock().expect("foreground lock") = id;
    }

    /// A checker the pumps call per chunk: is `id` the foreground task now?
    fn foreground_flag(&self, id: u64) -> Arc<dyn Fn() -> bool + Send + Sync> {
        // The registry outlives its pumps (they're aborted with the child on
        // drop), but a weak pointer keeps this honest either way.
        let foreground: Arc<StdMutex<Option<u64>>> = self.foreground_shared.clone();
        Arc::new(move || *foreground.lock().expect("foreground lock") == Some(id))
    }

    /// A registry logging under the OS temp directory — the default used by
    /// the shipped tool set (task logs are diagnostics, not project files).
    ///
    /// One directory per registry instance: task ids are per-registry, so a
    /// shared directory would let two sessions (or two harness processes)
    /// both create `task-1.log` and truncate each other's logs. Pid plus a
    /// process-wide counter make the path unique without a uuid dependency.
    pub fn in_temp() -> Arc<Self> {
        Self::in_temp_with_overflow(None)
    }

    /// [`Self::in_temp`], optionally preserving truncated output for retrieval.
    pub fn in_temp_with_overflow(store: Option<Arc<harness_compress::CcrStore>>) -> Arc<Self> {
        static INSTANCE: AtomicU64 = AtomicU64::new(0);
        let instance = INSTANCE.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir()
            .join("oxen-harness-tasks")
            .join(format!("{}-{instance}", std::process::id()));
        match store {
            Some(store) => Self::with_overflow(dir, store),
            None => Self::new(dir),
        }
    }

    /// Spawn `command` (via the platform shell, cwd `root`) as a background
    /// task, returning its id. Output streams to the task's log file and into
    /// bounded in-memory tails; the child gets no stdin.
    pub async fn spawn(
        &self,
        command: &str,
        root: &Path,
        max_tail: usize,
        env: &std::collections::BTreeMap<String, String>,
    ) -> Result<u64, ToolError> {
        self.spawn_labeled(command, command, root, max_tail, env)
            .await
    }

    /// [`Self::spawn`], with the task named by `label` rather than the
    /// command actually run: a foreground shell call runs its command
    /// wrapped in session-state plumbing, and every later status line,
    /// kill notice and delivery should show what the model wrote.
    pub async fn spawn_labeled(
        &self,
        command: &str,
        label: &str,
        root: &Path,
        max_tail: usize,
        env: &std::collections::BTreeMap<String, String>,
    ) -> Result<u64, ToolError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        tokio::fs::create_dir_all(&self.log_dir)
            .await
            .map_err(|e| ToolError::Execution(format!("create task log dir: {e}")))?;
        let log_path = self.log_dir.join(format!("task-{id}.log"));
        let log = Arc::new(Mutex::new(
            tokio::fs::File::create(&log_path)
                .await
                .map_err(|e| ToolError::Execution(format!("create task log: {e}")))?,
        ));

        let mut cmd = crate::shell::shell_command(command);
        cmd.current_dir(root)
            // Defaults first, the caller's environment second: a session that
            // exported its own PAGER (or CI, or TERM) keeps it.
            .envs(crate::shell::non_interactive_env())
            .envs(env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // Its own process group, so `kill` can reach the whole command tree
        // (a `sh -c` wrapping a server, the server's own workers, …).
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.as_std_mut().process_group(0);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| ToolError::Execution(format!("spawn `{command}`: {e}")))?;
        let pid = child.id().map(|p| p as i32);

        let stdout_tail = Arc::new(StdMutex::new(Some(BoundedText::new(max_tail))));
        let stderr_tail = Arc::new(StdMutex::new(Some(BoundedText::new(max_tail))));
        let progress = Progress {
            sender: self.progress.clone(),
            id,
            foreground: self.foreground_flag(id),
        };
        let out_pump = child
            .stdout
            .take()
            .map(|s| tokio::spawn(pump(s, log.clone(), stdout_tail.clone(), progress.clone())));
        let err_pump = child
            .stderr
            .take()
            .map(|s| tokio::spawn(pump(s, log.clone(), stderr_tail.clone(), progress)));

        let (done_tx, done_rx) = watch::channel(None);
        let reaped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reaped_flag = reaped.clone();
        let changed = self.changed.clone();
        tokio::spawn(async move {
            let status = child.wait().await;
            // The child is reaped: once the last group member is gone the OS
            // may recycle the pid, so flag it now — before the (possibly
            // slow) pump drain — to close the window where `kill` could
            // signal a recycled process group.
            reaped_flag.store(true, Ordering::Release);
            // Let the pumps drain what the pipes still hold before reporting
            // done, so "exited" status never races its own final output.
            if let Some(pump) = out_pump {
                let _ = pump.await;
            }
            if let Some(pump) = err_pump {
                let _ = pump.await;
            }
            let _ = done_tx.send(Some(TaskExit {
                code: status.ok().and_then(|s| s.code()),
                at: Instant::now(),
            }));
            changed.send_modify(|n| *n = n.wrapping_add(1));
        });

        self.tasks.lock().await.insert(
            id,
            TaskEntry {
                command: label.to_string(),
                log_path,
                pid,
                cursor: 0,
                done: done_rx,
                reaped,
                stdout_tail,
                stderr_tail,
                announced: false,
                started: Instant::now(),
                killed: false,
            },
        );
        self.bump();
        Ok(id)
    }

    /// A receiver that wakes whenever a task starts, ends, or is killed;
    /// read [`Self::snapshot`] after each wake. Ends when the registry is
    /// dropped.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    fn bump(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Every task the registry still holds, oldest first, each with the
    /// last line it printed.
    pub async fn snapshot(&self) -> Vec<TaskSummary> {
        let mut rows: Vec<(TaskSummary, PathBuf)> = {
            let tasks = self.tasks.lock().await;
            tasks
                .iter()
                .map(|(id, entry)| {
                    let exit = *entry.done.borrow();
                    (
                        TaskSummary {
                            id: *id,
                            command: entry.command.clone(),
                            running: exit.is_none(),
                            exit_code: exit.and_then(|e| e.code),
                            killed: entry.killed,
                            // A finished task's clock stops at its exit.
                            elapsed_secs: exit
                                .map_or_else(
                                    || entry.started.elapsed(),
                                    |e| e.at.saturating_duration_since(entry.started),
                                )
                                .as_secs(),
                            last_line: String::new(),
                        },
                        entry.log_path.clone(),
                    )
                })
                .collect()
        };
        rows.sort_by_key(|(t, _)| t.id);
        let mut out = Vec::with_capacity(rows.len());
        for (mut summary, log_path) in rows {
            let len = tokio::fs::metadata(&log_path)
                .await
                .map(|m| m.len())
                .unwrap_or(0);
            let (tail, _, _) = read_since(&log_path, len.saturating_sub(512), false).await;
            summary.last_line = tail
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .map(|l| harness_core::text::ellipsize(l.trim(), 120))
                .unwrap_or_default();
            out.push(summary);
        }
        out
    }

    /// How many tasks are still running.
    pub async fn running_count(&self) -> usize {
        self.tasks
            .lock()
            .await
            .values()
            .filter(|e| e.done.borrow().is_none())
            .count()
    }

    /// The last `max_bytes` of a task's log so far, without moving the
    /// `task_output` cursor — for the auto-background notice, so the model
    /// sees what the command was doing when it was converted.
    pub async fn peek_tail(&self, id: u64, max_bytes: u64) -> String {
        let log_path = {
            let tasks = self.tasks.lock().await;
            match tasks.get(&id) {
                Some(entry) => entry.log_path.clone(),
                None => return String::new(),
            }
        };
        let len = tokio::fs::metadata(&log_path)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        let (text, _, _) = read_since(&log_path, len.saturating_sub(max_bytes), false).await;
        text
    }

    /// The task's log from byte `from` on, and the offset to read from next,
    /// without moving the `task_output` cursor — for a host following a task
    /// live. Empty once nothing new has been written.
    pub async fn read_log(&self, id: u64, from: u64) -> (String, u64) {
        let log_path = {
            let tasks = self.tasks.lock().await;
            match tasks.get(&id) {
                Some(entry) => entry.log_path.clone(),
                None => return (String::new(), from),
            }
        };
        let (text, next, _) = read_since(&log_path, from, false).await;
        (text, next)
    }

    /// Wait up to `timeout` for task `id` to exit. `None` means it's still
    /// running when time ran out (the caller decides what that means —
    /// `run_shell` reports it as auto-backgrounded).
    pub async fn wait(&self, id: u64, timeout: Duration) -> Option<TaskExit> {
        let mut done = self.tasks.lock().await.get(&id)?.done.clone();
        tokio::time::timeout(timeout, async move {
            loop {
                if let Some(exit) = *done.borrow() {
                    return exit;
                }
                if done.changed().await.is_err() {
                    return TaskExit {
                        code: None,
                        at: Instant::now(),
                    };
                }
            }
        })
        .await
        .ok()
    }

    /// A completion signal for resources whose lifetime must follow a task
    /// beyond the foreground wait (for example the shell-state carrier a
    /// timed-out command may write just before exiting).
    pub(crate) async fn completion(&self, id: u64) -> Option<watch::Receiver<Option<TaskExit>>> {
        self.tasks
            .lock()
            .await
            .get(&id)
            .map(|entry| entry.done.clone())
    }

    /// The store output dropped from a result is parked in, when there is one.
    pub fn overflow_store(&self) -> Option<&Arc<harness_compress::CcrStore>> {
        self.overflow.as_ref()
    }

    /// Remove a finished task and hand back its bounded stdout/stderr tails —
    /// the foreground-completion path, matching `run_shell`'s classic output.
    ///
    /// When the tails dropped part of the output, the complete log (which is
    /// on disk right up until this call deletes it) is preserved in the
    /// overflow store first, and its `<<ccr:HASH>>` marker returned. That
    /// turns "the middle of your build log is gone forever" into one
    /// `retrieve_original` call.
    pub async fn take_streams(
        &self,
        id: u64,
    ) -> Option<(TaskExit, String, String, Option<String>)> {
        let entry = self.tasks.lock().await.remove(&id)?;
        let exit = (*entry.done.borrow())?;
        let take = |tail: &Arc<StdMutex<Option<BoundedText>>>| {
            tail.lock()
                .ok()
                .and_then(|mut t| t.take())
                .map(BoundedText::into_string)
                .unwrap_or_default()
        };
        let (stdout, stderr) = (take(&entry.stdout_tail), take(&entry.stderr_tail));

        let lost = harness_core::bounded::was_truncated(&stdout)
            || harness_core::bounded::was_truncated(&stderr);
        let marker = match (&self.overflow, lost) {
            (Some(store), true) => {
                // The whole log, not `read_since`'s tail window: the point is
                // to keep the middle that the bounded tails threw away.
                let full = tokio::fs::read_to_string(&entry.log_path)
                    .await
                    .unwrap_or_default();
                let clipped = harness_core::text::truncate_with_marker(
                    &full,
                    MAX_SPILL_BYTES as usize,
                    "\n… [output past 2MB not kept]",
                );
                (!clipped.is_empty()).then(|| {
                    harness_compress::ccr::marker(&store.put(&clipped), Some("full_output"))
                })
            }
            _ => None,
        };

        let _ = tokio::fs::remove_file(&entry.log_path).await;
        // The entry is gone: a host list that still shows it would be stale.
        self.bump();
        Some((exit, stdout, stderr, marker))
    }

    /// Status plus the output appended since the last check (or the last
    /// `TASK_OUTPUT_TAIL_CHARS` of it, when more arrived than fits). Once
    /// an exited task's output has been fully delivered, the entry and its
    /// log file are retired — a long session doesn't accumulate them.
    pub async fn output(&self, id: u64) -> Result<String, ToolError> {
        // Snapshot under the lock, then do the file I/O unlocked, so one slow
        // log read can't stall spawn/kill/wait for every other task.
        let (command, log_path, cursor, done) = {
            let tasks = self.tasks.lock().await;
            let entry = tasks
                .get(&id)
                .ok_or_else(|| ToolError::Execution(format!("no background task {id}")))?;
            (
                entry.command.clone(),
                entry.log_path.clone(),
                entry.cursor,
                entry.done.clone(),
            )
        };
        // Status read *before* the log: `done` is set only after the pumps
        // finish flushing, so "exited" here guarantees the log is complete —
        // a full read below means everything was delivered.
        let exit = *done.borrow();
        let status = match exit {
            Some(TaskExit {
                code: Some(code), ..
            }) => format!("exited with code {code}"),
            Some(TaskExit { code: None, .. }) => "exited on a signal".to_string(),
            None => "running".to_string(),
        };
        let (delta, new_cursor, skipped) = read_since(&log_path, cursor, exit.is_some()).await;

        let retire = exit.is_some() && skipped == 0;
        {
            let mut tasks = self.tasks.lock().await;
            if retire {
                tasks.remove(&id);
            } else if let Some(entry) = tasks.get_mut(&id) {
                // Concurrent checks race benignly: the cursor only advances.
                entry.cursor = entry.cursor.max(new_cursor);
                // This call just told the model the task ended; announcing it
                // again between turns would be an echo.
                entry.announced |= exit.is_some();
            }
        }
        if retire {
            let _ = tokio::fs::remove_file(&log_path).await;
            // Retiring changes the set a host lists, just as a spawn or exit
            // does; without the wake, the finished row lingers on screen.
            self.bump();
        }

        let skipped_note = if skipped > 0 {
            format!(
                "\n… [{skipped} bytes of new output omitted — full log: {}]",
                log_path.display()
            )
        } else {
            String::new()
        };
        let retired_note = if retire {
            "\n(final output delivered — task entry retired)"
        } else {
            ""
        };
        let body = if delta.is_empty() {
            "(no new output)".to_string()
        } else {
            delta
        };
        Ok(format!(
            "task {id} ({command}): {status}{retired_note}\n--- new output since last check ---{skipped_note}\n{body}"
        ))
    }

    /// Tasks that have finished since the last call, marking them announced.
    ///
    /// This is what closes the loop on "its final output will be delivered to
    /// you automatically": the host drains this between turns and injects the
    /// news, so the model never has to poll `task_output` to learn a build
    /// finished. Each task is reported once — a second call returns nothing
    /// for it — and a task whose output a foreground `run_shell` already
    /// returned ([`Self::take_streams`]) never appears at all, because that
    /// call removed its entry.
    pub async fn take_settled_unannounced(&self) -> Vec<SettledTask> {
        let mut settled = Vec::new();
        for (id, entry) in self.tasks.lock().await.iter_mut() {
            let Some(exit) = *entry.done.borrow() else {
                continue;
            };
            if entry.announced {
                continue;
            }
            entry.announced = true;
            settled.push(SettledTask {
                id: *id,
                command: entry.command.clone(),
                exit,
            });
        }
        settled.sort_by_key(|task| task.id);
        settled
    }

    /// Whether a finished task is still waiting for
    /// [`Self::take_settled_unannounced`] to deliver it.
    pub async fn has_settled_unannounced(&self) -> bool {
        self.tasks
            .lock()
            .await
            .values()
            .any(|entry| !entry.announced && entry.done.borrow().is_some())
    }

    /// Kill task `id`'s whole process group. The entry stays queryable so a
    /// final `task_output` can confirm the exit and read the last output.
    ///
    /// Whoever kills a task already knows how it ends, so the kill counts as
    /// its announcement: the signal exit is not re-delivered later as fresh
    /// "background task ended" news by [`Self::take_settled_unannounced`].
    pub async fn kill(&self, id: u64) -> Result<String, ToolError> {
        let mut tasks = self.tasks.lock().await;
        let entry = tasks
            .get_mut(&id)
            .ok_or_else(|| ToolError::Execution(format!("no background task {id}")))?;
        // `reaped` flips the instant the leader is waited on — after that the
        // OS may recycle the pid, so signalling the group is off the table.
        if entry.done.borrow().is_some() || entry.reaped.load(Ordering::Acquire) {
            return Ok(format!("task {id} had already exited"));
        }
        #[cfg(unix)]
        {
            if let Some(pid) = entry.pid {
                if !kill_process_group(pid).map_err(|e| {
                    ToolError::Execution(format!(
                        "could not stop task {id} (process group {pid}): {e}"
                    ))
                })? {
                    return Ok(format!("task {id} had already exited"));
                }
                entry.announced = true;
                entry.killed = true;
                let command = entry.command.clone();
                drop(tasks);
                self.bump();
                return Ok(format!("kill signal sent to task {id} ({command})"));
            }
        }
        Err(ToolError::Execution(format!(
            "task {id} cannot be killed on this platform"
        )))
    }
}

/// Returns false when the group has already exited. Never signal group zero
/// (our own process group) or let a negative identifier broaden the target.
#[cfg(unix)]
pub(crate) fn kill_process_group(pid: i32) -> std::io::Result<bool> {
    if pid <= 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "process group id must be positive",
        ));
    }
    // SAFETY: kill takes no pointers. The positive id belongs to a child
    // spawned as its own group leader; negation targets that group.
    #[allow(unsafe_code)]
    let result = unsafe { libc::kill(-pid, libc::SIGKILL) };
    if result == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(false)
    } else {
        Err(error)
    }
}

/// Copy one stream into the shared log file (raw bytes) and the bounded
/// in-memory tail (text). The tail decodes with a carry buffer so a
/// multibyte character split across two 8 KiB reads isn't torn into
/// replacement chars.
/// What a pump needs to report a chunk as live progress.
#[derive(Clone)]
struct Progress {
    sender: tokio::sync::broadcast::Sender<crate::ToolProgress>,
    id: u64,
    foreground: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl Progress {
    fn emit(&self, text: &str) {
        if (self.foreground)() {
            let _ = self.sender.send(crate::ToolProgress {
                name: crate::shell::RUN_SHELL_TOOL.to_string(),
                task_id: self.id,
                chunk: text.to_string(),
            });
        }
    }
}

async fn pump(
    mut reader: impl AsyncRead + Unpin,
    log: Arc<Mutex<tokio::fs::File>>,
    tail: Arc<StdMutex<Option<BoundedText>>>,
    progress: Progress,
) {
    let mut bytes = [0u8; 8192];
    let mut carry: Vec<u8> = Vec::new();
    loop {
        match reader.read(&mut bytes).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                {
                    let mut file = log.lock().await;
                    let _ = file.write_all(&bytes[..n]).await;
                    let _ = file.flush().await;
                }
                carry.extend_from_slice(&bytes[..n]);
                // Decode everything but a trailing incomplete sequence, which
                // stays in the carry for the next read to complete.
                let take = match std::str::from_utf8(&carry) {
                    Ok(_) => carry.len(),
                    Err(e) if e.error_len().is_none() => e.valid_up_to(),
                    // Genuinely invalid bytes: decode lossily and move on.
                    Err(_) => carry.len(),
                };
                if take > 0 {
                    let text = String::from_utf8_lossy(&carry[..take]);
                    if let Ok(mut tail) = tail.lock() {
                        if let Some(tail) = tail.as_mut() {
                            tail.push(&text);
                        }
                    }
                    progress.emit(&text);
                    carry.drain(..take);
                }
            }
        }
    }
    // A stream that ended mid-character still shows its last bytes.
    if !carry.is_empty() {
        if let Ok(mut tail) = tail.lock() {
            if let Some(tail) = tail.as_mut() {
                tail.push(&String::from_utf8_lossy(&carry));
            }
        }
    }
}

/// Read the log from `cursor` to its end, capped to the last
/// [`TASK_OUTPUT_TAIL_CHARS`] bytes of the delta. Returns the text, the new
/// cursor, and how many bytes of the delta were skipped.
///
/// The cursor advances to what was **actually read** (not the pre-read file
/// length — a still-running task appends during the read, and using the
/// stale length would re-emit the overlap on the next check). Unless
/// `final_read`, a trailing incomplete UTF-8 sequence is held back for the
/// next call to complete (the pump writes raw 8 KiB chunks, so EOF can land
/// mid-character).
async fn read_since(path: &Path, cursor: u64, final_read: bool) -> (String, u64, u64) {
    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return (String::new(), cursor, 0);
    };
    let len = file.metadata().await.map(|m| m.len()).unwrap_or(cursor);
    if len <= cursor {
        return (String::new(), cursor, 0);
    }
    let delta = len - cursor;
    let (start, skipped) = if delta > TASK_OUTPUT_TAIL_CHARS as u64 {
        (
            len - TASK_OUTPUT_TAIL_CHARS as u64,
            delta - TASK_OUTPUT_TAIL_CHARS as u64,
        )
    } else {
        (cursor, 0)
    };
    if file.seek(SeekFrom::Start(start)).await.is_err() {
        return (String::new(), cursor, 0);
    }
    let mut bytes = Vec::with_capacity((len - start) as usize);
    if file.read_to_end(&mut bytes).await.is_err() {
        return (String::new(), cursor, 0);
    }
    // A skip lands at an arbitrary byte offset: step past any leading UTF-8
    // continuation bytes so the tail doesn't open on a torn character.
    let lead = if skipped > 0 {
        bytes
            .iter()
            .take(4)
            .position(|b| (b & 0xC0) != 0x80)
            .unwrap_or_else(|| bytes.len().min(4))
    } else {
        0
    };
    // Hold back a trailing incomplete sequence for the next call.
    let mut keep = bytes.len();
    if !final_read {
        if let Err(e) = std::str::from_utf8(&bytes[lead..]) {
            if e.error_len().is_none() {
                keep = lead + e.valid_up_to();
            }
        }
    }
    let text = String::from_utf8_lossy(&bytes[lead..keep]).into_owned();
    (text, start + keep as u64, skipped)
}

/// Arguments to `task_output`.
#[derive(Deserialize, schemars::JsonSchema)]
pub struct TaskOutputArgs {
    /// The id `run_shell` returned when the task started (or auto-backgrounded).
    pub task_id: u64,
    /// Block up to this many ms for it to finish (default 0, max 120000).
    /// Use only when you have nothing else to do until it finishes.
    pub wait_ms: Option<u64>,
}

/// The longest a `task_output` call will block: the same ceiling as a
/// foreground `run_shell`. A turn blocked here is one the user can't talk
/// to; a finished task's output arrives (and wakes the agent) on its own.
const MAX_TASK_WAIT_MS: u64 = 120_000;

/// Check on a background task: status + output since the last check.
pub struct TaskOutputTool {
    tasks: Arc<BackgroundTasks>,
    /// Cuts a `wait_ms` block short when the user steers, for the same reason
    /// `run_shell` races its foreground wait.
    steer: Option<crate::steer::SteerSignal>,
}

impl TaskOutputTool {
    pub fn new(tasks: Arc<BackgroundTasks>) -> Self {
        Self { tasks, steer: None }
    }

    /// Abandon a `wait_ms` block as soon as the user says something.
    pub fn with_steer(mut self, signal: crate::steer::SteerSignal) -> Self {
        self.steer = Some(signal);
        self
    }
}

#[async_trait]
impl TypedTool for TaskOutputTool {
    const NAME: &'static str = TASK_OUTPUT_TOOL;
    type Args = TaskOutputArgs;

    fn description(&self) -> &str {
        "Check a background task started by run_shell: its status (running/exited) and the \
         output since the last check. A finished task's output reaches you on its own — use \
         this only to look in on one mid-run, never in a poll loop."
    }

    async fn run(&self, args: TaskOutputArgs, _call: &CallContext) -> Result<String, ToolError> {
        let wait_ms = args.wait_ms.unwrap_or(0).min(MAX_TASK_WAIT_MS);
        if wait_ms > 0 {
            let wait = self
                .tasks
                .wait(args.task_id, Duration::from_millis(wait_ms));
            match self.steer.clone() {
                Some(mut steer) => {
                    tokio::select! {
                        biased;
                        _ = wait => {}
                        _ = steer.wait() => {}
                    };
                }
                None => {
                    wait.await;
                }
            }
        }
        self.tasks.output(args.task_id).await
    }
}

/// Arguments to `kill_task`.
#[derive(Deserialize, schemars::JsonSchema)]
pub struct KillTaskArgs {
    /// The id of the background task to terminate.
    pub task_id: u64,
}

/// Terminate a background task (its whole process group).
pub struct KillTaskTool {
    tasks: Arc<BackgroundTasks>,
}

impl KillTaskTool {
    pub fn new(tasks: Arc<BackgroundTasks>) -> Self {
        Self { tasks }
    }
}

#[async_trait]
impl TypedTool for KillTaskTool {
    const NAME: &'static str = KILL_TASK_TOOL;
    type Args = KillTaskArgs;

    fn concurrency(&self) -> crate::Concurrency {
        crate::Concurrency::Exclusive
    }

    fn description(&self) -> &str {
        "Terminate a background task started by run_shell (kills its whole process group)."
    }

    async fn run(&self, args: KillTaskArgs, _call: &CallContext) -> Result<String, ToolError> {
        self.tasks.kill(args.task_id).await
    }
}

#[cfg(test)]
mod registry_tests {
    use super::*;

    #[tokio::test]
    async fn a_snapshot_lists_tasks_and_changes_wake_a_watcher() {
        let tasks = BackgroundTasks::in_temp();
        let mut changes = tasks.changes();
        let root = std::env::temp_dir();
        let id = tasks
            .spawn("echo one; sleep 30", &root, 4_000, &Default::default())
            .await
            .unwrap();
        // The spawn woke the watcher; the snapshot shows it running.
        assert!(changes.changed().await.is_ok());
        let listed = tasks.snapshot().await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, id);
        assert!(listed[0].running);
        assert!(listed[0].command.starts_with("echo one"));
        // Let the shell get its first line out before the kill lands.
        for _ in 0..50 {
            if !tasks.peek_tail(id, 64).await.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // A kill wakes it again and reads as a kill, not a crash.
        tasks.kill(id).await.unwrap();
        assert!(changes.changed().await.is_ok());
        let _ = tasks.wait(id, Duration::from_secs(5)).await;
        let listed = tasks.snapshot().await;
        assert!(!listed[0].running);
        assert!(listed[0].killed);
        assert_eq!(listed[0].exit_code, None);
        assert_eq!(listed[0].last_line, "one");
    }

    /// A finished task's row must leave a host's list the moment its output
    /// is delivered, whichever path retires it: the model reading the final
    /// `task_output` (or the host announcing it), or a foreground `run_shell`
    /// collecting its streams.
    #[tokio::test]
    async fn retiring_a_finished_task_wakes_a_watcher_with_an_empty_list() {
        let tasks = BackgroundTasks::in_temp();
        let root = std::env::temp_dir();
        for retire_via_output in [true, false] {
            let id = tasks
                .spawn("echo done", &root, 4_000, &Default::default())
                .await
                .unwrap();
            tasks.wait(id, Duration::from_secs(10)).await.unwrap();
            let mut changes = tasks.changes();
            changes.mark_unchanged();
            assert!(!tasks.snapshot().await.is_empty());

            if retire_via_output {
                let report = tasks.output(id).await.unwrap();
                assert!(report.contains("task entry retired"), "{report}");
            } else {
                assert!(tasks.take_streams(id).await.is_some());
            }
            assert!(
                changes.has_changed().unwrap(),
                "retiring a task (via output: {retire_via_output}) must wake list watchers"
            );
            assert!(tasks.snapshot().await.is_empty());
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn kill_rejects_ids_that_could_signal_unrelated_processes() {
        for pid in [0, -1, i32::MIN] {
            assert_eq!(
                kill_process_group(pid).unwrap_err().kind(),
                std::io::ErrorKind::InvalidInput
            );
        }
    }

    use super::*;

    fn temp_registry(dir: &Path) -> Arc<BackgroundTasks> {
        BackgroundTasks::new(dir.join("tasks"))
    }

    #[tokio::test]
    async fn background_task_streams_output_and_reports_exit() {
        let dir = tempfile::tempdir().unwrap();
        let tasks = temp_registry(dir.path());
        let id = tasks
            .spawn("echo hello-bg", dir.path(), 1000, &Default::default())
            .await
            .unwrap();
        // Wait for it to finish, then read.
        let exit = tasks.wait(id, Duration::from_secs(10)).await.unwrap();
        assert_eq!(exit.code, Some(0));
        let report = tasks.output(id).await.unwrap();
        assert!(report.contains("exited with code 0"), "{report}");
        assert!(report.contains("hello-bg"), "{report}");
        // Everything was delivered, so the entry (and its log) were retired.
        assert!(report.contains("task entry retired"), "{report}");
        assert!(
            tasks.output(id).await.is_err(),
            "retired task should be gone"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_kill_reports_the_task_and_leaves_it_running() {
        let dir = tempfile::tempdir().unwrap();
        let tasks = temp_registry(dir.path());
        let id = tasks
            .spawn("sleep 30", dir.path(), 1000, &Default::default())
            .await
            .unwrap();
        let pid = tasks
            .tasks
            .lock()
            .await
            .get_mut(&id)
            .unwrap()
            .pid
            .replace(0);
        let error = tasks.kill(id).await.unwrap_err().to_string();
        let unchanged = {
            let mut entries = tasks.tasks.lock().await;
            let entry = entries.get_mut(&id).unwrap();
            entry.pid = pid;
            !entry.killed && !entry.announced
        };
        tasks.kill(id).await.unwrap();
        tasks.wait(id, Duration::from_secs(10)).await.unwrap();
        assert!(
            error.contains(&format!("could not stop task {id}")),
            "{error}"
        );
        assert!(
            error.contains("process group id must be positive"),
            "{error}"
        );
        assert!(
            unchanged,
            "a rejected signal must not mark the task killed or announced"
        );
    }

    #[tokio::test]
    async fn kill_terminates_a_running_task() {
        let dir = tempfile::tempdir().unwrap();
        let tasks = temp_registry(dir.path());
        let id = tasks
            .spawn("sleep 30", dir.path(), 1000, &Default::default())
            .await
            .unwrap();
        let note = tasks.kill(id).await.unwrap();
        assert!(note.contains("kill signal sent"), "{note}");
        let exit = tasks.wait(id, Duration::from_secs(10)).await.unwrap();
        assert_eq!(exit.code, None, "killed → signal exit");
        let report = tasks.output(id).await.unwrap();
        assert!(report.contains("exited on a signal"), "{report}");
    }

    #[tokio::test]
    async fn a_finished_task_is_announced_exactly_once() {
        let dir = tempfile::tempdir().unwrap();
        let tasks = temp_registry(dir.path());
        let id = tasks
            .spawn("echo hi", dir.path(), 1000, &Default::default())
            .await
            .unwrap();
        tasks.wait(id, Duration::from_secs(10)).await.unwrap();

        assert!(tasks.has_settled_unannounced().await);
        let settled = tasks.take_settled_unannounced().await;
        assert!(!tasks.has_settled_unannounced().await);
        assert_eq!(settled.len(), 1, "{settled:?}");
        assert_eq!(settled[0].id, id);
        assert_eq!(settled[0].command, "echo hi");
        assert_eq!(settled[0].exit.code, Some(0));
        // Announced once: a second drain has nothing to say.
        assert!(tasks.take_settled_unannounced().await.is_empty());
    }

    #[tokio::test]
    async fn a_killed_task_is_not_announced_again() {
        // `kill_task` already told the model "kill signal sent"; delivering
        // "task N ended on a signal" at the next round would be news it made
        // itself.
        let dir = tempfile::tempdir().unwrap();
        let tasks = temp_registry(dir.path());
        let id = tasks
            .spawn("sleep 30", dir.path(), 1000, &Default::default())
            .await
            .unwrap();
        tasks.kill(id).await.unwrap();
        tasks.wait(id, Duration::from_secs(10)).await.unwrap();
        assert!(tasks.take_settled_unannounced().await.is_empty());
        // The entry is still there for a final look.
        assert!(tasks.output(id).await.unwrap().contains("signal"));
    }

    #[tokio::test]
    async fn a_running_task_is_not_announced() {
        let dir = tempfile::tempdir().unwrap();
        let tasks = temp_registry(dir.path());
        let id = tasks
            .spawn("sleep 30", dir.path(), 1000, &Default::default())
            .await
            .unwrap();
        assert!(tasks.take_settled_unannounced().await.is_empty());
        tasks.kill(id).await.unwrap();
    }

    #[tokio::test]
    async fn output_already_returned_in_the_foreground_is_not_announced() {
        let dir = tempfile::tempdir().unwrap();
        let tasks = temp_registry(dir.path());
        let id = tasks
            .spawn("echo foreground", dir.path(), 1000, &Default::default())
            .await
            .unwrap();
        tasks.wait(id, Duration::from_secs(10)).await.unwrap();
        // The foreground path consumed it; announcing it would be a duplicate.
        tasks.take_streams(id).await.expect("streams");
        assert!(tasks.take_settled_unannounced().await.is_empty());
    }

    #[tokio::test]
    async fn task_output_can_wait_for_the_task_to_finish() {
        let dir = tempfile::tempdir().unwrap();
        let tasks = temp_registry(dir.path());
        let tool = TaskOutputTool::new(tasks.clone());

        let slow = tasks
            .spawn(
                "sleep 0.2; echo done-waiting",
                dir.path(),
                1000,
                &Default::default(),
            )
            .await
            .unwrap();
        let out = tool
            .invoke(serde_json::json!({"task_id": slow, "wait_ms": 10_000}))
            .await
            .unwrap();
        assert!(out.contains("exited with code 0"), "{out}");
        assert!(out.contains("done-waiting"), "{out}");

        // Without a wait, the same check reports it as still running.
        let long = tasks
            .spawn("sleep 30", dir.path(), 1000, &Default::default())
            .await
            .unwrap();
        let out = tool
            .invoke(serde_json::json!({"task_id": long}))
            .await
            .unwrap();
        assert!(out.contains("running"), "{out}");
        tasks.kill(long).await.unwrap();
    }

    #[tokio::test]
    async fn a_steer_cuts_a_task_output_wait_short() {
        let dir = tempfile::tempdir().unwrap();
        let tasks = temp_registry(dir.path());
        let (notifier, signal) = crate::steer::steer_channel();
        let tool = Arc::new(TaskOutputTool::new(tasks.clone()).with_steer(signal));
        let id = tasks
            .spawn("sleep 30", dir.path(), 1000, &Default::default())
            .await
            .unwrap();

        let waiting = {
            let tool = tool.clone();
            tokio::spawn(async move {
                tool.invoke(serde_json::json!({"task_id": id, "wait_ms": 600_000}))
                    .await
                    .unwrap()
            })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        let steered_at = std::time::Instant::now();
        notifier.notify();
        let out = tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .expect("the steered wait should end promptly")
            .unwrap();

        assert!(
            steered_at.elapsed() < Duration::from_millis(500),
            "took {:?} to react to the steer",
            steered_at.elapsed()
        );
        assert!(out.contains("running"), "{out}");
        tasks.kill(id).await.unwrap();
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn spawned_tasks_get_the_non_interactive_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let tasks = temp_registry(dir.path());
        let id = tasks
            .spawn("echo [$PAGER]", dir.path(), 1000, &Default::default())
            .await
            .unwrap();
        tasks.wait(id, Duration::from_secs(10)).await.unwrap();
        let report = tasks.output(id).await.unwrap();
        assert!(report.contains("[cat]"), "{report}");
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn an_explicit_env_overrides_the_non_interactive_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let tasks = temp_registry(dir.path());
        let env = [("PAGER".to_string(), "less".to_string())]
            .into_iter()
            .collect();
        let id = tasks
            .spawn("echo [$PAGER]", dir.path(), 1000, &env)
            .await
            .unwrap();
        tasks.wait(id, Duration::from_secs(10)).await.unwrap();
        let report = tasks.output(id).await.unwrap();
        assert!(report.contains("[less]"), "{report}");
    }

    #[tokio::test]
    async fn unknown_task_ids_error_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let tasks = temp_registry(dir.path());
        assert!(tasks.output(99).await.is_err());
        assert!(tasks.kill(99).await.is_err());
    }
}
