//! Shell execution tool.
//!
//! Commands run inside the workspace (the sandbox), capturing stdout, stderr,
//! and the exit code. The model decides what to run; confining the cwd keeps
//! execution scoped to the open project. A timeout guards against hung
//! commands and output is capped so a runaway command cannot blow up the
//! model's context.
//!
//! Successive commands share a working directory and environment — see
//! [`session`] for why that isn't a long-lived shell process. Every command
//! also runs with the non-interactive defaults in [`non_interactive_env`].

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;

use crate::sandbox::Workspace;
use crate::{CallContext, ToolError, TypedTool};

pub mod minimize;
pub mod session;

use crate::steer::SteerSignal;
use session::ShellSession;

tokio::task_local! {
    /// Scoped to one supervised call so an interrupt cannot hit the next command.
    pub static STOP: Arc<tokio::sync::Notify>;
}

async fn stopped() {
    match STOP.try_with(Arc::clone) {
        Ok(signal) => signal.notified().await,
        Err(_) => std::future::pending().await,
    }
}

/// Tool name for [`ShellTool`].
pub const RUN_SHELL_TOOL: &str = "run_shell";

/// How long a foreground command is waited on before it is handed to the
/// background (1 minute). Not a kill switch and not a guess at how long work
/// takes: past a minute the agent is more useful doing something else, and the
/// task's final output is delivered when it lands.
const DEFAULT_TIMEOUT_MS: u64 = 60_000;
/// The longest a foreground command is waited on, whatever `timeout_ms`
/// asks for. A turn blocked on a command is a turn the user can't talk to,
/// and a model that wants to wait 20 minutes for a job is better served by
/// a background task it's woken for (see [`check_in_delay`]).
const MAX_FOREGROUND_MS: u64 = 120_000;
/// A command that opens with a `sleep` at least this long is a check-in:
/// "look at this again in N seconds". It runs detached from the start.
const CHECK_IN_MIN_SECS: f64 = 20.0;
/// Hard cap on how much stdout/stderr (each) is returned to the model.
const MAX_STREAM_CHARS: usize = 30_000;

/// The environment every agent-run command starts from.
///
/// A command that opens a pager or waits for a tty does not fail — it *hangs*,
/// burning the whole timeout and returning a screenful of escape codes for its
/// trouble. `git log` paging into `less`, a package manager asking to confirm,
/// a build printing color codes into the model's context: all of it is noise
/// the agent can neither see nor answer. These say "nobody is watching".
///
/// They are defaults, not overrides: the caller layers the session's
/// environment on top, so a user's own `export PAGER=less` still wins.
pub fn non_interactive_env() -> Vec<(&'static str, &'static str)> {
    vec![
        // Pagers block on a tty that will never arrive.
        ("PAGER", "cat"),
        ("GIT_PAGER", "cat"),
        ("LESS", "FRX"),
        // Git's own prompts: an editor for a commit message, a credential
        // prompt for a push. Both wait forever.
        ("GIT_EDITOR", "true"),
        ("GIT_TERMINAL_PROMPT", "0"),
        // Escape codes are tokens the model pays for and cannot read.
        ("NO_COLOR", "1"),
        ("TERM", "dumb"),
        // The flag half the ecosystem already checks for "don't be chatty,
        // don't be interactive".
        ("CI", "true"),
        ("DEBIAN_FRONTEND", "noninteractive"),
        ("HOMEBREW_NO_AUTO_UPDATE", "1"),
        ("PIP_NO_INPUT", "1"),
        ("npm_config_yes", "true"),
    ]
}

/// Run a shell command inside the workspace root.
pub struct ShellTool {
    workspace: Workspace,
    /// Background-task registry (shared with `task_output`/`kill_task`).
    /// `Some` enables `is_background` and timeout auto-backgrounding; `None`
    /// keeps the legacy behavior (a timed-out command is killed).
    tasks: Option<std::sync::Arc<crate::tasks::BackgroundTasks>>,
    /// Directory and environment carried between calls. Shared by `Arc` for
    /// the same reason the fs tools share their state: fleet lanes run against
    /// one registry, so they see one shell.
    session: Arc<Mutex<ShellSession>>,
    /// Fires when the user says something mid-turn; a foreground wait races
    /// against it so an interruption isn't stuck behind a slow command.
    steer: Option<SteerSignal>,
}

impl ShellTool {
    pub fn new(workspace: Workspace) -> Self {
        let session = Arc::new(Mutex::new(ShellSession::new(workspace.root())));
        Self {
            workspace,
            tasks: None,
            session,
            steer: None,
        }
    }

    /// A shell tool with background-task support: `is_background: true` runs
    /// detached, and a foreground command that hits its timeout converts to a
    /// background task instead of being killed. Share the same registry with
    /// the [`TaskOutputTool`]/[`KillTaskTool`] pair so ids resolve.
    ///
    /// [`TaskOutputTool`]: crate::tasks::TaskOutputTool
    /// [`KillTaskTool`]: crate::tasks::KillTaskTool
    pub fn with_tasks(
        workspace: Workspace,
        tasks: std::sync::Arc<crate::tasks::BackgroundTasks>,
    ) -> Self {
        let session = Arc::new(Mutex::new(ShellSession::new(workspace.root())));
        Self {
            workspace,
            tasks: Some(tasks),
            session,
            steer: None,
        }
    }

    /// Watch `signal` while waiting on a foreground command: when the user
    /// steers mid-command, hand it to the background immediately instead of
    /// making them wait out the timeout.
    pub fn with_steer(mut self, signal: SteerSignal) -> Self {
        self.steer = Some(signal);
        self
    }

    fn lock_session(&self) -> Result<std::sync::MutexGuard<'_, ShellSession>, ToolError> {
        self.session.lock().map_err(|_| {
            ToolError::Execution(
                "shell session is unavailable after a failed operation; start a new session".into(),
            )
        })
    }

    /// Fold a finished command's directory/environment back into the session.
    /// A missing report (the command called `exit`, or the shell died) leaves
    /// the previous state in place. Other read failures are reported.
    fn absorb(&self, carrier: Option<&StateFile>) -> Result<Option<String>, ToolError> {
        let Some(carrier) = carrier else {
            return Ok(None);
        };
        let report = match std::fs::read_to_string(carrier.path()) {
            Ok(report) => report,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(ToolError::Execution(format!(
                    "could not read shell state at {}: {error}",
                    carrier.path().display()
                )))
            }
        };
        Ok(self.lock_session()?.absorb(&report, self.workspace.root()))
    }

    fn append_session_note(&self, carrier: Option<&StateFile>, output: &mut String) {
        match self.absorb(carrier) {
            Ok(Some(note)) => output.push_str(&format!("\n[{note}]")),
            Ok(None) => {}
            Err(error) => output.push_str(&format!(
                "\n[The command finished, but shell state could not be updated: {error}. \
                 The command output above is retained; do not repeat completed work.]"
            )),
        }
    }

    /// Wait for a foreground command, cutting the wait short if the user
    /// steers. Without a steer signal this is just the timeout.
    async fn wait_or_steer(
        &self,
        tasks: &crate::tasks::BackgroundTasks,
        id: u64,
        timeout: Duration,
    ) -> Waited {
        fn settle(exit: Option<crate::tasks::TaskExit>) -> Waited {
            match exit {
                Some(_) => Waited::Exited,
                None => Waited::TimedOut,
            }
        }
        match self.steer.clone() {
            // Biased so a command that finished in the same instant the user
            // steered still reports its real result.
            Some(mut steer) => tokio::select! {
                biased;
                exit = tasks.wait(id, timeout) => settle(exit),
                _ = steer.wait() => Waited::Steered,
            },
            None => settle(tasks.wait(id, timeout).await),
        }
    }
}

/// Arguments to `run_shell`.
#[derive(Deserialize, schemars::JsonSchema)]
pub struct ShellArgs {
    /// Command line to execute via the shell.
    pub command: String,
    /// Foreground wait before it is backgrounded, in ms (default 60000).
    pub timeout_ms: Option<u64>,
    /// Run detached: returns a task id immediately instead of waiting. Use for
    /// servers and long builds; its final output reaches you automatically.
    pub is_background: Option<bool>,
}

#[async_trait]
impl TypedTool for ShellTool {
    const NAME: &'static str = RUN_SHELL_TOOL;
    type Args = ShellArgs;

    fn concurrency(&self) -> crate::Concurrency {
        crate::Concurrency::Exclusive
    }

    fn description(&self) -> &str {
        "Run a shell command; returns exit code, stdout, stderr. Directory and exported \
         variables persist between calls. Waits up to 60s (`timeout_ms`, max 120000); a \
         command still running then becomes a background task whose output is delivered to \
         you when it finishes — never poll, do other work. `is_background: true` starts \
         servers and long builds detached. To check something later, run \
         `sleep <secs> && <check>`: it is scheduled and wakes you with its output even after \
         your turn ends, so end your turn rather than wait. Prefer `find_files`/\
         `search_files`/`read_file` over `find`/`grep`/`cat`, and `write_file`/`edit_file` \
         over redirects/`sed`."
    }

    async fn run(&self, args: ShellArgs, _call: &CallContext) -> Result<String, ToolError> {
        let command = &args.command;
        let timeout_ms = args.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
        let background = args.is_background.unwrap_or(false);
        // Only with a task registry: without one nothing could deliver it.
        let check_in = (self.tasks.is_some() && !background)
            .then(|| check_in_delay(command))
            .flatten();
        let detached = background || check_in.is_some();
        let (cwd, env) = {
            let session = self.lock_session()?;
            (session.cwd().to_path_buf(), session.env().clone())
        };
        // A background command inherits the session's directory and
        // environment but never changes them: a dev server left running must
        // not decide where the next foreground command lands.
        let carrier = (!detached).then(StateFile::new);
        let to_run = match &carrier {
            Some(state) => ShellSession::wrap(command, state.path()),
            None => command.clone(),
        };

        if let Some(tasks) = &self.tasks {
            let id = tasks
                .spawn_labeled(&to_run, command, &cwd, MAX_STREAM_CHARS, &env)
                .await?;
            if let Some(delay) = check_in {
                return Ok(scheduled(id, delay, command));
            }
            if background {
                return Ok(format!(
                    "started background task {id}: {command}\n\
                     Its final output will be delivered to you automatically when it \
                     finishes — keep working on other things, do not poll. Stop it early \
                     with kill_task."
                ));
            }
            // While waited on, the command's output streams to the UI.
            tasks.set_foreground(Some(id));
            let timeout_ms = timeout_ms.min(MAX_FOREGROUND_MS);
            let outcome = tokio::select! {
                exit = self.wait_or_steer(tasks, id, Duration::from_millis(timeout_ms)) => Some(exit),
                _ = stopped() => None,
            };
            tasks.set_foreground(None);
            let Some(outcome) = outcome else {
                tasks.kill(id).await?;
                tasks
                    .wait(id, Duration::from_secs(2))
                    .await
                    .ok_or_else(|| {
                        ToolError::Execution(format!("waiting for cancelled task {id}"))
                    })?;
                return Err(ToolError::Execution("command cancelled".into()));
            };
            return match outcome {
                Waited::Exited => {
                    let (exit, stdout, stderr, overflow) = tasks
                        .take_streams(id)
                        .await
                        .ok_or_else(|| ToolError::Execution("task vanished".into()))?;
                    let mut out = finished_output(
                        command,
                        exit.code,
                        &stdout,
                        &stderr,
                        tasks.overflow_store().map(Arc::as_ref),
                    );
                    // Output past the cap isn't gone, just parked.
                    if let Some(marker) = overflow {
                        out.push_str(&format!(
                            "\n[the omitted middle is kept: call retrieve_original with {marker}]"
                        ));
                    }
                    self.append_session_note(carrier.as_ref(), &mut out);
                    Ok(out)
                }
                // The timeout is a patience limit, not a kill switch: the
                // command keeps running as a background task, so slow builds
                // and accidentally-foregrounded servers are never lost work.
                // Bounded, though — past the cap of live tasks, revert to the
                // classic kill so runaway commands can't accumulate forever.
                // Only for the timeout: a steered command is one the user is
                // engaged with right now, and killing it would discard work
                // they may well still want.
                Waited::TimedOut | Waited::Steered => {
                    // The command's trailer may create this file only when the
                    // now-background task eventually exits. Keep its RAII owner
                    // alive until then so the final environment (including
                    // credentials) cannot be stranded in the temp directory.
                    if let (Some(carrier), Some(done)) = (carrier, tasks.completion(id).await) {
                        carrier.remove_when_done(done);
                    }
                    if outcome == Waited::TimedOut
                        && tasks.running_count().await > crate::tasks::MAX_AUTO_BACKGROUND_TASKS
                    {
                        let _ = tasks.kill(id).await;
                        return Ok(format!(
                            "exit_code: timeout\ncommand exceeded {timeout_ms} ms and was \
                             terminated ({} background tasks are already running — check or \
                             kill some with task_output/kill_task): {command}",
                            crate::tasks::MAX_AUTO_BACKGROUND_TASKS
                        ));
                    }
                    // Show what it was doing, so the model can judge whether
                    // to keep it or kill_task it.
                    let tail = tasks.peek_tail(id, 2_000).await;
                    let headline = match outcome {
                        Waited::Steered => STEERED_EARLY.to_string(),
                        _ => format!("command exceeded {timeout_ms} ms: {command}"),
                    };
                    Ok(backgrounded(id, &headline, &tail))
                }
            };
        }

        // Legacy path (no task registry): bounded capture, kill on timeout.
        let output = crate::process::run_bounded(
            shell_command(&to_run)
                .current_dir(&cwd)
                .envs(non_interactive_env())
                .envs(&env),
            Duration::from_millis(timeout_ms),
            MAX_STREAM_CHARS,
        )
        .await
        .map_err(|e| ToolError::Execution(format!("spawn `{command}`: {e}")))?;
        if output.timed_out {
            return Ok(format!(
                "exit_code: timeout\ncommand exceeded {timeout_ms} ms and was terminated: {command}"
            ));
        }
        let mut out = finished_output(command, output.code, &output.stdout, &output.stderr, None);
        self.append_session_note(carrier.as_ref(), &mut out);
        Ok(out)
    }
}

/// How a foreground wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waited {
    Exited,
    TimedOut,
    Steered,
}

/// The first line of a steer-triggered background: the user's message is the
/// point, not the command's timing.
const STEERED_EARLY: &str =
    "Backgrounded early to handle an incoming message; the command keeps running.";

/// The result for a command that outlived the foreground wait, in either
/// direction. The promise of automatic delivery is the whole point: without
/// it the model burns calls polling `task_output`.
/// How long a command waits before doing anything, when it opens with a
/// `sleep` long enough to make it a check-in (`sleep 600 && ./status.sh`,
/// `sleep 5m; curl …`, or a bare `sleep 90` used as a timer).
///
/// Waiting in the foreground for that blocks the whole turn: the user can't
/// talk to the agent, and each poll re-reads the conversation. Run detached,
/// the agent carries on or ends its turn, and the output wakes it.
pub fn check_in_delay(command: &str) -> Option<Duration> {
    let rest = command.trim_start().strip_prefix("sleep ")?.trim_start();
    let (amount, after) = rest.split_at(
        rest.find(|c: char| c.is_whitespace() || c == ';' || c == '&')
            .unwrap_or(rest.len()),
    );
    let after = after.trim_start();
    if !(after.is_empty() || after.starts_with("&&") || after.starts_with(';')) {
        return None;
    }
    let (number, scale) = match amount.char_indices().last()? {
        (i, 's') => (&amount[..i], 1.0),
        (i, 'm') => (&amount[..i], 60.0),
        (i, 'h') => (&amount[..i], 3600.0),
        _ => (amount, 1.0),
    };
    let secs = number.parse::<f64>().ok()? * scale;
    (secs.is_finite() && secs >= CHECK_IN_MIN_SECS).then(|| Duration::from_secs_f64(secs))
}

/// Every wake-up re-reads the whole conversation, usually after the
/// provider's prompt cache has expired, so a fixed-interval poll of a long
/// job costs a full-price request each time whether or not anything
/// changed. Said where the model has just scheduled one, not in the tool
/// description: it is advice for this moment, and the schema is resent on
/// every call.
const WAIT_FOR_CHANGE_HINT: &str = "Each check-in wakes you to re-read this whole conversation. \
     If you are only waiting for something to change (a job to finish, a step to be reached, \
     a file to appear), poll inside one command and let it exit when that happens, e.g. \
     `until <done-check>; do sleep 120; done; <report>` with `is_background: true`: you \
     are woken once, when there is something to act on.";

/// What `run_shell` says when it schedules a check-in.
fn scheduled(id: u64, delay: Duration, command: &str) -> String {
    let mins = delay.as_secs() / 60;
    let when = match (mins, delay.as_secs() % 60) {
        (0, secs) => format!("{secs}s"),
        (m, 0) => format!("{m}m"),
        (m, secs) => format!("{m}m{secs}s"),
    };
    format!(
        "scheduled check-in (task {id}) in {when}: {command}\n\
         It runs in the background. Its output will be delivered to you automatically, and \
         you will be woken to act on it even if your turn has ended — do not wait or poll \
         for it. Carry on with other work, or end your turn now and tell the user when \
         you'll check back.\n{WAIT_FOR_CHANGE_HINT}"
    )
}

fn backgrounded(id: u64, headline: &str, tail: &str) -> String {
    format!(
        "exit_code: still-running\n{headline}\n\
         Backgrounded as task {id}; its final output will be delivered to you \
         automatically when it finishes — keep working on other things, do not poll.\n\
         --- output so far ---\n{tail}"
    )
}

/// The temp file one command writes its final directory and environment to,
/// removed when the call is done. A file rather than an extra file descriptor
/// because `tokio::process` offers no portable way to hand a child fd 3, and
/// the state is small and short-lived.
struct StateFile(std::path::PathBuf);

impl StateFile {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self(std::env::temp_dir().join(format!(
            "oxen-harness-shell-{}-{n}.state",
            std::process::id()
        )))
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }

    fn remove_when_done(
        self,
        mut done: tokio::sync::watch::Receiver<Option<crate::tasks::TaskExit>>,
    ) {
        tokio::spawn(async move {
            loop {
                if done.borrow().is_some() || done.changed().await.is_err() {
                    break;
                }
            }
            drop(self);
        });
    }
}

impl Drop for StateFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A finished command's result, with the output of well-known noisy
/// commands condensed (see [`minimize`]). What was dropped stays reachable:
/// parked in `store` behind a `retrieve_original` marker when there is one,
/// otherwise by re-running the command piped, which is never condensed.
fn finished_output(
    command: &str,
    code: Option<i32>,
    stdout: &str,
    stderr: &str,
    store: Option<&harness_compress::CcrStore>,
) -> String {
    let Some(condensed) = minimize::condense(command, stdout, stderr) else {
        let mut out = format_streams(code, stdout, stderr);
        if code == Some(0) && minimize::piped_test_failure(command, stdout, stderr) {
            out.push_str("\n[Build or test output indicates failure. A pipeline may report only the last command’s status. Check the producer’s exit code directly.]");
        }
        return out;
    };
    // Without a store the dropped lines aren't kept. Re-running to see them
    // isn't suggested: a push or an install isn't safe to repeat.
    let how = store.map(|store| {
        let original = format_streams(code, stdout, stderr);
        let marker = harness_compress::ccr::marker(&store.put(&original), Some("full_output"));
        format!("; for the full output, call retrieve_original with {marker}")
    });
    let mut out = format_streams(code, &condensed.stdout, &condensed.stderr);
    out.push_str(&format!(
        "\n[condensed: {} lines of progress and passing-test output dropped{}]",
        condensed.dropped_lines,
        how.unwrap_or_default()
    ));
    out
}

/// The classic `run_shell` result shape: exit code, stdout, stderr.
fn format_streams(code: Option<i32>, stdout: &str, stderr: &str) -> String {
    let code = code
        .map(|c| c.to_string())
        .unwrap_or_else(|| "signal".to_string());
    format!("exit_code: {code}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}")
}

#[cfg(windows)]
pub fn shell_command(command: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("cmd");
    cmd.arg("/C").arg(command);
    cmd
}

#[cfg(not(windows))]
pub fn shell_command(command: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("sh");
    cmd.arg("-c").arg(command);
    cmd
}

#[cfg(test)]
mod tests {
    #[test]
    fn state_read_errors_preserve_completed_command_output() {
        let dir = tempfile::tempdir().unwrap();
        let tool = ShellTool::new(Workspace::new(dir.path()).unwrap());
        let carrier = StateFile(dir.path().join("invalid-state"));
        std::fs::write(carrier.path(), [0xff]).unwrap();
        let mut output = "exit_code: 0\ncompleted-once".to_string();
        tool.append_session_note(Some(&carrier), &mut output);
        assert!(output.starts_with("exit_code: 0\ncompleted-once"));
        assert!(output.contains("could not read shell state"));
        assert!(output.contains("invalid-state"));
        assert!(output.contains("do not repeat completed work"));
    }

    #[tokio::test]
    async fn a_poisoned_session_refuses_to_execute_commands() {
        let dir = tempfile::tempdir().unwrap();
        let tool = ShellTool::new(Workspace::new(dir.path()).unwrap());
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = tool.session.lock().unwrap();
            panic!("simulate incomplete shell state update");
        }));
        let error = tool
            .invoke(serde_json::json!({"command": "touch should-not-exist"}))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("shell session"));
        assert!(error.to_string().contains("start a new session"));
        assert!(!dir.path().join("should-not-exist").exists());
    }

    use super::*;

    #[tokio::test]
    async fn runs_command_and_captures_stdout() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::new(dir.path()).unwrap();
        let out = ShellTool::new(ws)
            .invoke(serde_json::json!({"command": "echo hello-ox"}))
            .await
            .unwrap();
        assert!(out.contains("hello-ox"));
        assert!(out.contains("exit_code: 0"));
    }

    #[tokio::test]
    async fn runs_in_workspace_root() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("marker.txt"), "x").unwrap();
        let ws = Workspace::new(dir.path()).unwrap();
        let out = ShellTool::new(ws)
            .invoke(serde_json::json!({"command": "ls"}))
            .await
            .unwrap();
        assert!(out.contains("marker.txt"));
    }

    #[tokio::test]
    async fn times_out_long_commands() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::new(dir.path()).unwrap();
        let started = std::time::Instant::now();
        let out = ShellTool::new(ws)
            .invoke(serde_json::json!({"command": "sleep 30", "timeout_ms": 100}))
            .await
            .unwrap();
        assert!(out.contains("exit_code: timeout"));
        // The whole tree dies with the shell: a surviving `sleep` would hold
        // the output pipes open until the drain gives up seconds later.
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "timed-out command lingered for {:?}",
            started.elapsed()
        );
    }

    /// A passing test run reaches the model as its summary, and the full
    /// output is one `retrieve_original` call away.
    #[tokio::test]
    async fn a_noisy_known_command_is_condensed_and_the_original_kept() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::new(dir.path()).unwrap();
        let store = Arc::new(harness_compress::CcrStore::default());
        let tasks = crate::tasks::BackgroundTasks::in_temp_with_overflow(Some(store.clone()));
        let tool = ShellTool::with_tasks(ws, tasks);
        // A stand-in `cargo` on PATH that prints a passing test run.
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let script = bin.join("cargo");
        std::fs::write(
            &script,
            "#!/bin/sh\nfor i in $(seq 1 120); do echo \"test tests::case_$i ... ok\"; done\n\
             echo 'test result: ok. 120 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let command = format!("PATH={}:$PATH cargo test", bin.display());
        let out = tool
            .invoke(serde_json::json!({ "command": command }))
            .await
            .unwrap();
        assert!(out.contains("exit_code: 0"), "{out}");
        assert!(!out.contains("... ok"), "{out}");
        assert!(out.contains("120 passed"), "{out}");
        assert!(out.contains("[condensed: 120 lines"), "{out}");
        let hash = out
            .split("<<ccr:")
            .nth(1)
            .and_then(|rest| rest.split([' ', '>']).next())
            .expect("a retrieve marker");
        assert!(store
            .get(hash)
            .unwrap()
            .contains("test tests::case_77 ... ok"));
    }

    #[test]
    fn a_leading_sleep_long_enough_is_a_check_in() {
        let secs = |c: &str| check_in_delay(c).map(|d| d.as_secs());
        assert_eq!(
            secs("sleep 1200 && .venv/bin/python sweep.py status"),
            Some(1200)
        );
        assert_eq!(secs("sleep 90; curl -s localhost:8000/health"), Some(90));
        assert_eq!(secs("sleep 5m && ./status.sh"), Some(300));
        assert_eq!(secs("  sleep 1.5h"), Some(5400));
        assert_eq!(secs("sleep 600&&ls"), Some(600));
        assert_eq!(
            secs("sleep 2 && cargo test"),
            None,
            "a short pause isn't one"
        );
        assert_eq!(secs("sleep 60 | cat"), None);
        assert_eq!(
            secs("cargo build && sleep 600"),
            None,
            "the sleep must come first"
        );
        assert_eq!(secs("sleep $DELAY && x"), None);
    }

    /// The pattern from a real session: the model slept 20 minutes in the
    /// foreground, 55 times, with the user locked out of the chat.
    #[tokio::test]
    async fn a_check_in_returns_at_once_and_its_output_is_delivered_later() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::new(dir.path()).unwrap();
        let tasks = crate::tasks::BackgroundTasks::in_temp();
        let tool = ShellTool::with_tasks(ws, tasks.clone());
        let out = tool
            .invoke(serde_json::json!({
                "command": "sleep 20 && echo checked",
                "timeout_ms": 1_260_000
            }))
            .await
            .unwrap();
        assert!(out.starts_with("scheduled check-in (task "), "{out}");
        assert!(out.contains("in 20s"), "{out}");
        assert!(
            out.contains("until <done-check>"),
            "it says how to wait for a change instead of polling: {out}"
        );
        assert_eq!(tasks.running_count().await, 1, "it runs detached");
        tasks.kill(1).await.unwrap();
    }

    #[tokio::test]
    async fn a_requested_foreground_wait_is_capped() {
        const { assert!(MAX_FOREGROUND_MS < 1_260_000) };
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::new(dir.path()).unwrap();
        let tasks = crate::tasks::BackgroundTasks::in_temp();
        let tool = ShellTool::with_tasks(ws, tasks);
        // A short command still returns its output, whatever it asked for.
        let out = tool
            .invoke(serde_json::json!({"command": "echo hi", "timeout_ms": 1_260_000}))
            .await
            .unwrap();
        assert!(out.contains("hi"), "{out}");
    }

    #[test]
    fn piped_test_failure_warns_without_changing_the_shell_status() {
        let hint = "pipeline";
        for (cmd, out, err) in [
            (
                "pytest -q 2>&1 | tail",
                "===== 1 failed, 12 passed =====",
                "",
            ),
            ("go test ./... | tail", "", "--- FAIL: TestScope (0.1s)"),
            ("go test | tail", "FAIL\texample", ""),
            ("cd repo && CI=1 pytest 2>&1 | tail -10", "2 failed", ""),
            (
                "cd repo && export CI=1 && go test ./... 2>&1 | head | tail",
                "--- FAIL: TestFlags",
                "",
            ),
            (
                "cd src && echo ready\npython -m pytest | tail",
                "FAILED tests/test_cli.py",
                "",
            ),
            ("cd src && npm test | tee log", "FAIL test/foo.ts", ""),
            (
                "env CI=1 go test -run 'a|b' | tail",
                "--- FAIL: TestRoundTrip",
                "",
            ),
            (
                "cd src && timeout 60 python -m pytest -q | tee results",
                "1 failed",
                "",
            ),
            (
                "echo start; cargo check 2>&1 | tail -4; echo done",
                "error[E0425]: unknown",
                "",
            ),
            (
                "npx tsc --noEmit 2>&1 | head",
                "src/lib.ts(1,4): error TS2345: incompatible",
                "",
            ),
            ("npm run build | head", "error TS2322: incompatible", ""),
            ("timeout 1m uv run python -m pytest | head", "1 failed", ""),
        ] {
            let result = finished_output(cmd, Some(0), out, err, None);
            assert!(result.starts_with(&format_streams(Some(0), out, err)));
            assert!(result.contains(hint), "{result}");
        }
        for (cmd, code, out) in [
            (
                "cargo test | tail",
                0,
                "test result: ok. 10 passed; 0 failed",
            ),
            ("pytest || true", 0, "1 failed"),
            ("pytest | tail", 1, "1 failed"),
            ("pytest && cat old.log 2>&1 | tail", 0, "1 failed"),
            ("echo FAILED | cat", 0, "FAILED"),
            ("cat output | grep FAIL", 0, "FAIL test/foo.ts"),
            ("go test -run 'a|b'", 0, "FAIL test/foo.ts"),
            ("printf 'cargo test | tail'", 0, "test result: FAILED"),
            (
                "echo 'pytest | tail'; cat log | tail",
                0,
                "FAILED example.py",
            ),
            ("cat <<'END'\npytest | tail\nEND", 0, "FAILED example.py"),
            ("npx tsc | tail", 0, "Found 0 errors."),
            ("cargo run -- print-log | tail", 0, "FAIL old"),
            ("cargo check | head", 0, "error[Example]: fixture"),
            ("go test ./... | tail", 0, "ok\tpkg\t0.1s"),
        ] {
            assert_eq!(
                finished_output(cmd, Some(code), out, "", None),
                format_streams(Some(code), out, "")
            );
        }
    }

    #[tokio::test]
    async fn reports_nonzero_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::new(dir.path()).unwrap();
        let out = ShellTool::new(ws)
            .invoke(serde_json::json!({"command": "exit 3"}))
            .await
            .unwrap();
        assert!(out.contains("exit_code: 3"));
    }

    fn task_shell(
        dir: &std::path::Path,
    ) -> (ShellTool, std::sync::Arc<crate::tasks::BackgroundTasks>) {
        let ws = Workspace::new(dir).unwrap();
        let tasks = crate::tasks::BackgroundTasks::new(dir.join(".task-logs"));
        (ShellTool::with_tasks(ws, tasks.clone()), tasks)
    }

    #[tokio::test]
    async fn background_command_returns_a_task_id_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let (tool, tasks) = task_shell(dir.path());
        let out = tool
            .invoke(serde_json::json!({"command": "echo bg-hi", "is_background": true}))
            .await
            .unwrap();
        assert!(out.contains("started background task 1"), "{out}");
        // The task ran for real: wait, then read its output through the registry.
        tasks
            .wait(1, std::time::Duration::from_secs(10))
            .await
            .expect("task should finish");
        let report = tasks.output(1).await.unwrap();
        assert!(report.contains("bg-hi"), "{report}");
    }

    #[tokio::test]
    async fn foreground_timeout_converts_to_a_background_task() {
        let dir = tempfile::tempdir().unwrap();
        let (tool, tasks) = task_shell(dir.path());
        let out = tool
            .invoke(serde_json::json!({"command": "sleep 5; echo finally", "timeout_ms": 100}))
            .await
            .unwrap();
        // Not killed: converted, with the id to follow up on.
        assert!(out.contains("Backgrounded as task 1"), "{out}");
        assert!(out.contains("do not poll"), "{out}");
        let report = tasks.output(1).await.unwrap();
        assert!(report.contains("running"), "{report}");
        // The task is named by the command the model wrote, not the wrapper
        // that captures the session's cwd/env: that plumbing (and its temp
        // path) is noise on every later task_output, kill_task and delivery.
        assert!(
            report.starts_with("task 1 (sleep 5; echo finally): running"),
            "{report}"
        );
        assert!(!report.contains("__oxen_rc"), "{report}");
        // Clean up so the sleep doesn't outlive the test.
        tasks.kill(1).await.unwrap();
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn a_completed_timed_out_command_removes_its_state_carrier() {
        let dir = tempfile::tempdir().unwrap();
        let (tool, tasks) = task_shell(dir.path());
        let secret = format!(
            "carrier-secret-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let command = format!("sleep 0.1; export OXEN_CARRIER_SECRET={secret}");
        let out = tool
            .invoke(serde_json::json!({"command": command, "timeout_ms": 10}))
            .await
            .unwrap();
        assert!(out.contains("Backgrounded as task 1"), "{out}");
        tasks
            .wait(1, Duration::from_secs(10))
            .await
            .expect("task should finish");

        // The cleanup listener and the task completion signal are scheduled
        // independently; yield briefly until the listener observes completion.
        for _ in 0..20 {
            tokio::task::yield_now().await;
            let leaked = std::fs::read_dir(std::env::temp_dir())
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("oxen-harness-shell-")
                })
                .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
                .any(|contents| contents.contains(&secret));
            if !leaked {
                return;
            }
        }
        panic!("the completed command left its environment carrier behind");
    }

    #[tokio::test]
    async fn foreground_with_tasks_keeps_the_classic_output_shape() {
        let dir = tempfile::tempdir().unwrap();
        let (tool, _tasks) = task_shell(dir.path());
        let out = tool
            .invoke(serde_json::json!({"command": "echo classic; echo err >&2; exit 3"}))
            .await
            .unwrap();
        assert!(out.contains("exit_code: 3"), "{out}");
        assert!(out.contains("--- stdout ---"), "{out}");
        assert!(out.contains("classic"), "{out}");
        assert!(out.contains("--- stderr ---"), "{out}");
        assert!(out.contains("err"), "{out}");
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn a_cd_persists_to_the_next_command() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/marker.txt"), "x").unwrap();
        let tool = ShellTool::new(Workspace::new(dir.path()).unwrap());

        let first = tool
            .invoke(serde_json::json!({"command": "cd src"}))
            .await
            .unwrap();
        assert!(first.contains("working directory is now"), "{first}");

        // Without persistence this would list the project root instead.
        let second = tool
            .invoke(serde_json::json!({"command": "ls"}))
            .await
            .unwrap();
        assert!(second.contains("marker.txt"), "{second}");
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn an_export_persists_to_the_next_command() {
        let dir = tempfile::tempdir().unwrap();
        let tool = ShellTool::new(Workspace::new(dir.path()).unwrap());

        tool.invoke(serde_json::json!({"command": "export OXEN_TEST_TOKEN=sekret"}))
            .await
            .unwrap();
        let out = tool
            .invoke(serde_json::json!({"command": "echo \"[$OXEN_TEST_TOKEN]\""}))
            .await
            .unwrap();

        assert!(out.contains("[sekret]"), "{out}");
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn a_cd_out_of_the_project_does_not_stick() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("root-marker.txt"), "x").unwrap();
        let tool = ShellTool::new(Workspace::new(dir.path()).unwrap());

        let out = tool
            .invoke(serde_json::json!({"command": "cd /"}))
            .await
            .unwrap();
        assert!(out.contains("outside the project"), "{out}");

        let after = tool
            .invoke(serde_json::json!({"command": "ls"}))
            .await
            .unwrap();
        assert!(after.contains("root-marker.txt"), "{after}");
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn the_wrapper_does_not_disturb_exit_codes_or_output() {
        let dir = tempfile::tempdir().unwrap();
        let tool = ShellTool::new(Workspace::new(dir.path()).unwrap());

        let out = tool
            .invoke(serde_json::json!({"command": "echo out; echo err >&2; exit 7"}))
            .await
            .unwrap();

        assert!(out.contains("exit_code: 7"), "{out}");
        assert!(out.contains("out"), "{out}");
        assert!(out.contains("err"), "{out}");
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn a_background_command_inherits_the_directory_without_changing_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        let (tool, tasks) = task_shell(dir.path());
        tool.invoke(serde_json::json!({"command": "cd src"}))
            .await
            .unwrap();

        let out = tool
            .invoke(serde_json::json!({"command": "pwd", "is_background": true}))
            .await
            .unwrap();
        assert!(out.contains("started background task"), "{out}");
        tasks
            .wait(2, std::time::Duration::from_secs(10))
            .await
            .expect("task should finish");
        let report = tasks.output(2).await.unwrap();
        // It ran in the session's directory…
        assert!(report.contains("src"), "{report}");

        // …and left it alone for the next foreground command.
        let after = tool
            .invoke(serde_json::json!({"command": "pwd"}))
            .await
            .unwrap();
        assert!(after.contains("src"), "{after}");
    }

    #[tokio::test]
    async fn truncated_output_is_recoverable_instead_of_lost() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::new(dir.path()).unwrap();
        let store = std::sync::Arc::new(harness_compress::CcrStore::default());
        let tasks = crate::tasks::BackgroundTasks::with_overflow(
            dir.path().join(".task-logs"),
            store.clone(),
        );
        let tool = ShellTool::with_tasks(ws, tasks);

        #[cfg(not(windows))]
        let command = "for i in $(seq 1 4000); do echo \"line $i of the build log\"; done";
        #[cfg(windows)]
        let command = "powershell -NoProfile -Command \"1..4000 | % { 'line ' + $_ }\"";
        let out = tool
            .invoke(serde_json::json!({"command": command, "timeout_ms": 60000}))
            .await
            .unwrap();

        // The model sees head and tail, and is told the middle is retrievable.
        assert!(out.contains("characters omitted"), "{out}");
        assert!(out.contains("retrieve_original"), "{out}");
        let hash = out
            .split("<<ccr:")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .expect("marker in output")
            .to_string();
        let full = store.get(&hash).expect("full output kept");
        // The middle — the part the model could never otherwise see again.
        assert!(full.contains("line 2000 of the build log"), "middle lost");
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn commands_run_with_the_non_interactive_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let (tool, _tasks) = task_shell(dir.path());
        let out = tool
            .invoke(serde_json::json!({"command": "echo $PAGER $GIT_TERMINAL_PROMPT $CI"}))
            .await
            .unwrap();
        assert!(out.contains("cat 0 true"), "{out}");
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn the_legacy_path_gets_the_non_interactive_defaults_too() {
        let dir = tempfile::tempdir().unwrap();
        let tool = ShellTool::new(Workspace::new(dir.path()).unwrap());
        let out = tool
            .invoke(serde_json::json!({"command": "echo [$PAGER]"}))
            .await
            .unwrap();
        assert!(out.contains("[cat]"), "{out}");
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn a_session_export_overrides_the_non_interactive_default() {
        let dir = tempfile::tempdir().unwrap();
        let (tool, _tasks) = task_shell(dir.path());
        tool.invoke(serde_json::json!({"command": "export PAGER=less"}))
            .await
            .unwrap();
        let out = tool
            .invoke(serde_json::json!({"command": "echo [$PAGER]"}))
            .await
            .unwrap();
        assert!(out.contains("[less]"), "{out}");
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn a_steer_backgrounds_a_slow_command_early() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::new(dir.path()).unwrap();
        let tasks = crate::tasks::BackgroundTasks::new(dir.path().join(".task-logs"));
        let (notifier, signal) = crate::steer::steer_channel();
        let tool = Arc::new(ShellTool::with_tasks(ws, tasks.clone()).with_steer(signal));

        let running = {
            let tool = tool.clone();
            tokio::spawn(async move {
                tool.invoke(serde_json::json!({"command": "sleep 5"}))
                    .await
                    .unwrap()
            })
        };
        // Let the command get going, then interrupt it.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let steered_at = std::time::Instant::now();
        notifier.notify();
        let out = tokio::time::timeout(Duration::from_secs(5), running)
            .await
            .expect("the steered wait should end promptly")
            .unwrap();

        // The whole point: the user isn't stuck behind the default minute.
        assert!(
            steered_at.elapsed() < Duration::from_millis(500),
            "took {:?} to react to the steer",
            steered_at.elapsed()
        );
        assert!(out.contains("Backgrounded early"), "{out}");
        assert!(out.contains("Backgrounded as task 1"), "{out}");
        tasks.kill(1).await.unwrap();
    }

    #[tokio::test]
    async fn drains_large_output_but_retains_only_the_bound() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::new(dir.path()).unwrap();
        #[cfg(not(windows))]
        let command = "yes x | head -c 200000";
        #[cfg(windows)]
        let command = "powershell -NoProfile -Command \"'x' * 200000\"";
        let out = ShellTool::new(ws)
            .invoke(serde_json::json!({"command": command}))
            .await
            .unwrap();
        assert!(out.chars().count() < MAX_STREAM_CHARS + 500);
        assert!(out.contains("characters omitted"));
    }
}
