//! The session's status file: `~/.oxen-harness/sessions/<pid>.json`.
//!
//! A terminal that hosts several agents (a multiplexer, a session board) needs
//! to know which ones are working, which are waiting on a person, and which
//! have finished — without scraping the screen. An interactive session keeps
//! this small file current for as long as it runs:
//!
//! ```json
//! {"pid":4242,"sessionId":"…","cwd":"/work/app","status":"waiting",
//!  "waitingFor":"approve shell: git push","lastPrompt":"ship it",
//!  "lastMessage":"Pushing now.","startedAt":1798394880996,
//!  "statusUpdatedAt":1798395318800,"version":"0.9.0"}
//! ```
//!
//! `status` is `busy` (a turn is running), `waiting` (stopped on an approval
//! or a question only the person can answer) or `idle` (ready for the next
//! message). Times are unix milliseconds. Readers should match `pid` against
//! the process they see in the terminal: a file whose process is gone is
//! swept on the next start, not the moment the process dies.
//!
//! Everything here is best effort. A status that can't be written must never
//! get in the way of the session it describes.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

/// How much of a prompt or reply the file keeps: enough for a one-line card.
const PREVIEW_CHARS: usize = 600;

/// How much of what the session is waiting on the file keeps.
const WAITING_CHARS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Idle,
    Busy,
    Waiting,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    pid: u32,
    session_id: String,
    cwd: String,
    status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    waiting_for: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_message: Option<String>,
    started_at: u64,
    status_updated_at: u64,
    version: &'static str,
}

/// One session's status file and what it currently says.
struct Presence {
    path: PathBuf,
    record: Record,
}

impl Presence {
    fn new(dir: &Path, pid: u32, session_id: &str, cwd: &Path) -> Self {
        let now = now_millis();
        Self {
            path: dir.join(format!("{pid}.json")),
            record: Record {
                pid,
                session_id: session_id.to_string(),
                cwd: cwd.display().to_string(),
                status: Status::Idle,
                waiting_for: None,
                last_prompt: None,
                last_message: None,
                started_at: now,
                status_updated_at: now,
                version: env!("CARGO_PKG_VERSION"),
            },
        }
    }

    fn set(&mut self, status: Status, waiting_for: Option<String>) {
        if self.record.status != status || self.record.waiting_for != waiting_for {
            self.record.status_updated_at = now_millis();
        }
        self.record.status = status;
        self.record.waiting_for = waiting_for;
        self.write();
    }

    fn switch_session(&mut self, session_id: &str) {
        self.record.session_id = session_id.to_string();
        self.record.last_prompt = None;
        self.record.last_message = None;
        self.write();
    }

    /// Replace the file in one step, so a reader never sees half of it.
    /// `NamedTempFile` creates it 0600 on Unix, so prompts and replies stay
    /// private to the user.
    fn write(&self) {
        let Some(dir) = self.path.parent() else {
            return;
        };
        let Ok(json) = serde_json::to_vec(&self.record) else {
            return;
        };
        let Ok(mut file) = tempfile::NamedTempFile::new_in(dir) else {
            return;
        };
        if std::io::Write::write_all(&mut file, &json).is_ok() {
            let _ = file.persist(&self.path);
        }
    }
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The start of `text`, on its own terms: trimmed, and cut on a character
/// boundary with an ellipsis when there was more.
fn preview(text: &str, max_chars: usize) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let mut cut: String = text.chars().take(max_chars).collect();
    if cut.chars().count() < text.chars().count() {
        cut.push('…');
    }
    Some(cut)
}

fn slot() -> &'static Mutex<Option<Presence>> {
    static SLOT: OnceLock<Mutex<Option<Presence>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

fn with(update: impl FnOnce(&mut Presence)) {
    if let Ok(mut slot) = slot().lock() {
        if let Some(presence) = slot.as_mut() {
            update(presence);
        }
    }
}

/// Removes the status file when the session ends normally.
pub(crate) struct Guard;

impl Drop for Guard {
    fn drop(&mut self) {
        end();
    }
}

/// Start reporting this interactive session's status. The file goes away when
/// the returned guard drops; call [`end`] before a `process::exit`, which runs
/// no destructors.
pub(crate) fn begin(session_id: &str, cwd: &Path) -> Guard {
    let Ok(base) = harness_config::paths::base_dir() else {
        return Guard;
    };
    let dir = base.join("sessions");
    if std::fs::create_dir_all(&dir).is_err() {
        return Guard;
    }
    sweep(&dir);
    let presence = Presence::new(&dir, std::process::id(), session_id, cwd);
    presence.write();
    if let Ok(mut slot) = slot().lock() {
        *slot = Some(presence);
    }
    Guard
}

/// Stop reporting and remove the file.
pub(crate) fn end() {
    if let Ok(mut slot) = slot().lock() {
        if let Some(presence) = slot.take() {
            let _ = std::fs::remove_file(presence.path);
        }
    }
}

/// Remove files left by sessions that ended without cleaning up.
#[cfg(unix)]
fn sweep(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let pid = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| stem.parse::<i32>().ok());
        let Some(pid) = pid.and_then(rustix::process::Pid::from_raw) else {
            continue;
        };
        // Only "no such process" means it is gone: a process we may not signal
        // is still a process.
        if rustix::process::test_kill_process(pid) == Err(rustix::io::Errno::SRCH) {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(not(unix))]
fn sweep(_dir: &Path) {}

/// A turn started on `session_id`, with `prompt` when the person typed one.
pub(crate) fn busy(session_id: &str, prompt: Option<&str>) {
    with(|presence| {
        presence.record.session_id = session_id.to_string();
        if let Some(prompt) = prompt.and_then(|p| preview(p, PREVIEW_CHARS)) {
            presence.record.last_prompt = Some(prompt);
        }
        presence.set(Status::Busy, None);
    });
}

/// The turn is over; `last_message` is the reply it ended on, if it said anything.
pub(crate) fn idle(session_id: &str, last_message: Option<&str>) {
    with(|presence| {
        presence.record.session_id = session_id.to_string();
        if let Some(message) = last_message.and_then(|m| preview(m, PREVIEW_CHARS)) {
            presence.record.last_message = Some(message);
        }
        presence.set(Status::Idle, None);
    });
}

/// The REPL moved onto another session (`/resume`, `/fork`, `/rewind`).
pub(crate) fn switch_session(session_id: &str) {
    with(|presence| presence.switch_session(session_id));
}

/// The turn is stopped on something only the person can answer. It counts as
/// busy again when the returned guard drops.
pub(crate) fn waiting(what: &str) -> Waiting {
    let what = preview(what, WAITING_CHARS);
    with(|presence| presence.set(Status::Waiting, what));
    Waiting
}

pub(crate) struct Waiting;

impl Drop for Waiting {
    fn drop(&mut self) {
        with(|presence| {
            if presence.record.status == Status::Waiting {
                presence.set(Status::Busy, None);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(presence: &Presence) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(&presence.path).unwrap()).unwrap()
    }

    #[test]
    fn the_file_is_named_for_the_process_and_says_what_a_reader_needs() {
        let dir = tempfile::tempdir().unwrap();
        let presence = Presence::new(dir.path(), 4242, "abc", Path::new("/work/app"));
        presence.write();
        assert_eq!(presence.path, dir.path().join("4242.json"));
        let json = read(&presence);
        assert_eq!(json["pid"], 4242);
        assert_eq!(json["sessionId"], "abc");
        assert_eq!(json["cwd"], "/work/app");
        assert_eq!(json["status"], "idle");
        assert!(json["startedAt"].as_u64().unwrap() > 0);
        // Nothing has been asked or said yet, so the keys are simply absent.
        assert!(json.get("waitingFor").is_none());
        assert!(json.get("lastPrompt").is_none());
    }

    #[test]
    fn waiting_names_what_for_and_leaving_it_clears_that() {
        let dir = tempfile::tempdir().unwrap();
        let mut presence = Presence::new(dir.path(), 1, "abc", Path::new("/w"));
        presence.set(Status::Waiting, Some("approve shell: git push".into()));
        let json = read(&presence);
        assert_eq!(json["status"], "waiting");
        assert_eq!(json["waitingFor"], "approve shell: git push");

        presence.set(Status::Busy, None);
        let json = read(&presence);
        assert_eq!(json["status"], "busy");
        assert!(json.get("waitingFor").is_none());
    }

    #[test]
    fn the_status_time_moves_only_when_the_status_does() {
        let dir = tempfile::tempdir().unwrap();
        let mut presence = Presence::new(dir.path(), 1, "abc", Path::new("/w"));
        presence.record.status_updated_at = 5;
        presence.set(Status::Idle, None);
        assert_eq!(presence.record.status_updated_at, 5);
        presence.set(Status::Busy, None);
        assert!(presence.record.status_updated_at > 5);
    }

    #[test]
    fn a_new_waiting_prompt_moves_the_status_time() {
        let dir = tempfile::tempdir().unwrap();
        let mut presence = Presence::new(dir.path(), 1, "abc", Path::new("/w"));
        presence.set(Status::Waiting, Some("approve shell: git push".into()));
        presence.record.status_updated_at = 5;
        presence.set(Status::Waiting, Some("approve shell: git push".into()));
        assert_eq!(presence.record.status_updated_at, 5);
        presence.set(Status::Waiting, Some("approve write: notes.txt".into()));
        assert!(presence.record.status_updated_at > 5);
    }

    #[test]
    fn previews_are_trimmed_and_cut_on_a_character() {
        assert_eq!(preview("  hi  ", PREVIEW_CHARS).as_deref(), Some("hi"));
        assert_eq!(preview(" \n ", PREVIEW_CHARS), None);
        let long = "é".repeat(PREVIEW_CHARS + 10);
        let cut = preview(&long, PREVIEW_CHARS).unwrap();
        assert_eq!(cut.chars().count(), PREVIEW_CHARS + 1);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn a_waiting_prompt_is_cut_to_its_own_limit_with_an_ellipsis() {
        let long = "a".repeat(WAITING_CHARS + 50);
        let cut = preview(&long, WAITING_CHARS).unwrap();
        assert_eq!(cut.chars().count(), WAITING_CHARS + 1);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn switching_sessions_replaces_the_old_prompt_and_reply() {
        let dir = tempfile::tempdir().unwrap();
        let mut presence = Presence::new(dir.path(), 1, "abc", Path::new("/w"));
        presence.record.last_prompt = Some("ship it".into());
        presence.record.last_message = Some("done".into());
        presence.switch_session("def");
        let json = read(&presence);
        assert_eq!(json["sessionId"], "def");
        assert!(json.get("lastPrompt").is_none());
        assert!(json.get("lastMessage").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_sweep_removes_only_json_files_whose_process_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let mine = dir.path().join(format!("{}.json", std::process::id()));
        // No process can have this pid: it is above every platform's limit.
        let gone = dir.path().join("2147483646.json");
        let other = dir.path().join("notes.txt");
        let numeric_other = dir.path().join("2147483646.txt");
        for path in [&mine, &gone, &other, &numeric_other] {
            std::fs::write(path, "{}").unwrap();
        }
        sweep(dir.path());
        assert!(mine.exists());
        assert!(!gone.exists());
        assert!(other.exists());
        assert!(numeric_other.exists());
    }
}
