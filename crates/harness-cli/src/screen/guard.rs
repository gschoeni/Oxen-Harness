//! Puts the conversation back into the terminal when the harness is killed.
//!
//! The conversation is on the alternate screen, which goes away with whoever
//! asked for it, and a process killed outright can't print anything first. So
//! a second, idle process waits on a pipe from this one. The system closes the
//! pipe however this one ends. If no word came that all is well, the second
//! process leaves the alternate screen and prints the conversation from the
//! history store.

use std::io::{BufRead, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::Result;

use super::doc::{Detail, Doc};
use super::{pictures, workspace_of, LEAVE, RESTORE};
use crate::theme::Ui;

/// The hidden argument that makes this program the one waiting.
pub(crate) const ARG: &str = "__restore-conversation";

const DONE: &str = "done";
const LEFT: &str = "left";

/// Long enough to read a long conversation, short enough that a kill still
/// feels like one.
const PATIENCE: Duration = Duration::from_secs(3);

static GUARD: Mutex<Option<Guard>> = Mutex::new(None);

fn lock() -> Option<MutexGuard<'static, Option<Guard>>> {
    GUARD
        .lock()
        .map_err(|e| tracing::warn!("a killed session won't be printed back: {e}"))
        .ok()
}

struct Guard {
    child: Child,
    told: String,
}

impl Guard {
    fn tell(&mut self, line: &str) {
        if let Some(pipe) = self.child.stdin.as_mut() {
            // A guard that died can't be told anything, and costs only what
            // it was there to add.
            let _ = writeln!(pipe, "{line}");
        }
    }
}

/// Must run while stdout is still the terminal, which the guard inherits.
pub(super) fn begin() {
    if cfg!(test) {
        return;
    }
    let child = std::env::current_exe().and_then(|program| {
        let mut command = Command::new(program);
        command
            .arg(ARG)
            .stdin(Stdio::piped())
            .stdout(Stdio::inherit())
            .stderr(Stdio::null());
        // Ctrl-C and a kill of the whole job go to the process group, and this
        // process has to outlive both.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        command.spawn()
    });
    match child {
        Ok(child) => {
            if let Some(mut guard) = lock() {
                *guard = Some(Guard {
                    child,
                    told: String::new(),
                });
            }
        }
        Err(e) => tracing::warn!("a killed session won't be printed back: {e}"),
    }
}

/// Keep the guard up to date with what it would have to print.
pub(super) fn follow(session: &str, detail: Detail) {
    let mut guard = lock();
    let Some(guard) = guard.as_mut().and_then(|g| g.as_mut()) else {
        return;
    };
    let line = format!("{} {session}", detail.name());
    if guard.told != line {
        guard.tell(&line);
        guard.told = line;
    }
}

/// The session ended by itself and prints its own conversation.
pub(super) fn end() {
    let guard = lock().and_then(|mut guard| guard.take());
    if let Some(mut guard) = guard {
        guard.tell(DONE);
        drop(guard.child.stdin.take());
        let _ = guard.child.wait();
    }
}

/// The terminal is back on its own screen, but the conversation isn't on it yet.
pub(super) fn left() {
    if let Some(guard) = lock().as_mut().and_then(|g| g.as_mut()) {
        guard.tell(LEFT);
    }
}

/// This process was told to stop. Waiting for the conversation to be printed
/// keeps it above the shell's next prompt.
pub(super) fn print_now() {
    let guard = lock().and_then(|mut guard| guard.take());
    let Some(mut guard) = guard else { return };
    drop(guard.child.stdin.take());
    let began = Instant::now();
    while began.elapsed() < PATIENCE && matches!(guard.child.try_wait(), Ok(None)) {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// What to do about the end of the pipe.
#[derive(Debug, PartialEq)]
struct Last {
    session: String,
    detail: Detail,
    left: bool,
}

fn listen(pipe: impl BufRead) -> Option<Last> {
    let mut last = None;
    for line in pipe.lines().map_while(std::io::Result::ok) {
        match line.as_str() {
            DONE => return None,
            LEFT => {
                if let Some(Last { left, .. }) = last.as_mut() {
                    *left = true;
                }
            }
            line => {
                let (detail, session) = line.split_once(' ')?;
                last = Some(Last {
                    session: session.to_string(),
                    detail: Detail::named(detail)?,
                    left: false,
                });
            }
        }
    }
    last
}

/// The whole life of the second process.
pub(crate) fn wait() -> Result<()> {
    let Some(last) = listen(std::io::stdin().lock()) else {
        return Ok(());
    };
    let mut out = std::io::stdout().lock();
    if !last.left {
        write!(out, "{LEAVE}{RESTORE}")?;
        out.flush()?;
    }
    let theme = harness_theme::Store::open()
        .map(|s| s.load_active())
        .unwrap_or_default();
    let ui = Ui::detect(std::sync::Arc::new(theme));
    let (cols, _) = crossterm::terminal::size().unwrap_or((80, 24));
    let store = crate::endpoint::open_store()?;
    for row in conversation(&ui, &store, &last, cols as usize)? {
        // The dead process may have left the terminal in raw mode, where a new
        // line doesn't go back to the first column.
        write!(out, "\r{row}\x1b[K\r\n")?;
    }
    out.flush()?;
    Ok(())
}

fn conversation(
    ui: &Ui,
    store: &harness_store::HistoryStore,
    last: &Last,
    cols: usize,
) -> Result<Vec<String>> {
    let mut doc = Doc::new(ui.clone(), last.detail, workspace_of(store, &last.session));
    for message in store.stored_messages_after(&last.session, -1)? {
        doc.append(message);
    }
    doc.resize(cols, 1);
    let mut rows = pictures::for_scrollback(doc.unprinted_rows());
    rows.push(String::new());
    rows.push(format!(
        "  {}",
        ui.dim(&format!(
            "oxen-harness was stopped · oxen-harness --resume {} picks it up again",
            last.session
        ))
    ));
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_end_without_a_word_prints_the_conversation() {
        let heard = |text: &str| listen(std::io::Cursor::new(text.to_string()));
        let last = |detail, left| Last {
            session: "b".into(),
            detail,
            left,
        };
        assert_eq!(
            heard("steps a\neverything b\n"),
            Some(last(Detail::All, false))
        );
        assert_eq!(heard("steps b\nleft\n"), Some(last(Detail::Steps, true)));
        assert_eq!(heard("steps b\ndone\n"), None);
        assert_eq!(heard(""), None, "nothing was on the screen yet");
    }

    #[test]
    fn the_conversation_comes_back_from_the_store() {
        let store = harness_store::HistoryStore::open_in_memory().unwrap();
        let session = store.create_session(&Default::default()).unwrap();
        for (role, text) in [("user", "a question"), ("assistant", "an answer")] {
            let message = serde_json::json!({"role": role, "content": text});
            store.append_message(&session, &message).unwrap();
        }
        let last = Last {
            session: session.clone(),
            detail: Detail::Steps,
            left: false,
        };
        let rows = conversation(&Ui::plain(), &store, &last, 80).unwrap();
        let text = rows.join("\n");
        assert!(text.contains("a question") && text.contains("an answer"));
        assert!(text.contains(&format!("--resume {session}")), "{text}");
    }
}
