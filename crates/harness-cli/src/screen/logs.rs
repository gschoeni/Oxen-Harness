//! What is written to stderr while the harness has the screen. Logs come from
//! any thread at any time, and printed there they would land on top of the
//! conversation.

use std::io::{self, BufRead, BufReader};
use std::os::fd::OwnedFd;
use std::sync::{mpsc, OnceLock};

/// The terminal's own stderr. A panic has to be able to find it from anywhere.
static TERMINAL: OnceLock<OwnedFd> = OnceLock::new();

pub(super) struct Logs(mpsc::Receiver<String>);

impl Logs {
    pub(super) fn begin() -> io::Result<Self> {
        let (from, to) = rustix::pipe::pipe()?;
        let terminal = rustix::io::fcntl_dupfd_cloexec(rustix::stdio::stderr(), 3)?;
        let (lines, logs) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(std::fs::File::from(from)).split(b'\n') {
                let Ok(line) = line else { break };
                let line = String::from_utf8_lossy(&line).into_owned();
                if lines.send(line).is_err() {
                    break;
                }
            }
        });
        rustix::stdio::dup2_stderr(&to)?;
        TERMINAL.get_or_init(|| terminal);
        Ok(Self(logs))
    }

    pub(super) fn take(&self) -> Vec<String> {
        self.0.try_iter().collect()
    }
}

pub(super) fn end() {
    if let Some(terminal) = TERMINAL.get() {
        let _ = rustix::stdio::dup2_stderr(terminal);
    }
}
