//! What is written to stderr while the harness has the screen. Logs come from
//! any thread at any time, and printed there they would land on top of the
//! conversation.

use std::io::{self, BufRead, BufReader};
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex, PoisonError};

/// The terminal's own stderr. A panic has to be able to find it from anywhere.
static TERMINAL: Mutex<Option<OwnedFd>> = Mutex::new(None);

#[derive(Clone)]
pub(super) struct Logs(Arc<Mutex<Vec<String>>>);

impl Logs {
    pub(super) fn begin() -> io::Result<Self> {
        let (from, to) = rustix::pipe::pipe()?;
        let terminal = rustix::io::fcntl_dupfd_cloexec(rustix::stdio::stderr(), 3)?;
        let logs = Self(Arc::default());
        let lines = logs.0.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(std::fs::File::from(from)).split(b'\n') {
                let Ok(line) = line else { break };
                let line = String::from_utf8_lossy(&line).into_owned();
                let mut lines = lines.lock().unwrap_or_else(PoisonError::into_inner);
                lines.push(line);
            }
        });
        rustix::stdio::dup2_stderr(&to)?;
        *TERMINAL.lock().unwrap_or_else(PoisonError::into_inner) = Some(terminal);
        Ok(logs)
    }

    pub(super) fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// Send stderr to the terminal again.
pub(super) fn end() {
    let terminal = TERMINAL
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Some(terminal) = terminal {
        let _ = rustix::stdio::dup2_stderr(&terminal);
    }
}
