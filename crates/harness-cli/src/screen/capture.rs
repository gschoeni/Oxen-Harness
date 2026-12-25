//! Output printed while something other than the screen has the terminal: a
//! slash command, its pickers, a warning between turns.
//!
//! They all write to stdout as if the terminal were theirs. While one runs,
//! stdout is a pseudo terminal whose bytes go two ways. The real terminal gets
//! them at once, which keeps pickers working. An emulator gets them too, and what
//! is left on it afterwards joins the conversation and outlasts the next repaint.

use std::io::{self, Read, Write};
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::{Mode, OFlags};
use rustix::pty::{grantpt, openpt, ptsname, unlockpt, OpenptFlags};
use rustix::termios::{tcsetwinsize, Winsize};

/// Tall enough that a picker redrawing upwards finds the rows it drew, where
/// the real terminal would have scrolled.
const RECORDED_ROWS: u16 = 1_000;

const POLL_MS: i64 = 20;

pub(super) struct Capture {
    stdout: OwnedFd,
    /// `None` when stderr was sent somewhere else to begin with.
    stderr: Option<OwnedFd>,
    done: Arc<AtomicBool>,
    reader: JoinHandle<Option<Vec<String>>>,
}

impl Capture {
    /// `make_room` waits for the first output, since a command that prints
    /// nothing shouldn't move anything.
    pub(super) fn begin(
        cols: u16,
        rows: u16,
        make_room: String,
        takes_stderr: bool,
    ) -> io::Result<Self> {
        io::stdout().flush()?;
        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY)?;
        grantpt(&master)?;
        unlockpt(&master)?;
        let path = ptsname(&master, Vec::new())?;
        let slave = rustix::fs::open(path, OFlags::RDWR | OFlags::NOCTTY, Mode::empty())?;
        let size = Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        tcsetwinsize(&slave, size)?;
        let stdout = rustix::io::fcntl_dupfd_cloexec(rustix::stdio::stdout(), 3)?;
        let terminal = std::fs::File::from(stdout.try_clone()?);
        let stderr = match takes_stderr {
            true => Some(rustix::io::fcntl_dupfd_cloexec(rustix::stdio::stderr(), 3)?),
            false => None,
        };
        rustix::stdio::dup2_stdout(&slave)?;
        if stderr.is_some() {
            if let Err(e) = rustix::stdio::dup2_stderr(&slave) {
                // Nobody reads the pseudo terminal yet, so stdout has to go back.
                rustix::stdio::dup2_stdout(&stdout)?;
                return Err(e.into());
            }
        }
        let done = Arc::new(AtomicBool::new(false));
        let finished = done.clone();
        let reader =
            std::thread::spawn(move || relay(master, terminal, cols, &make_room, &finished));
        Ok(Self {
            stdout,
            stderr,
            done,
            reader,
        })
    }

    /// `None` when the terminal was never touched.
    pub(super) fn end(self) -> Option<Vec<String>> {
        let _ = io::stdout().flush();
        let _ = rustix::stdio::dup2_stdout(&self.stdout);
        if let Some(stderr) = &self.stderr {
            let _ = rustix::stdio::dup2_stderr(stderr);
        }
        self.done.store(true, Ordering::Release);
        self.reader.join().unwrap_or_default()
    }
}

fn relay(
    master: OwnedFd,
    mut terminal: std::fs::File,
    cols: u16,
    make_room: &str,
    finished: &AtomicBool,
) -> Option<Vec<String>> {
    let mut from = std::fs::File::from(master);
    let mut screen: Option<Recorder> = None;
    let mut buf = [0u8; 8192];
    loop {
        // Read before polling, since whatever was written before the end is
        // already waiting by then, and an empty poll after it means all of it.
        let last = finished.load(Ordering::Acquire);
        let wait = Timespec {
            tv_sec: 0,
            tv_nsec: if last { 0 } else { POLL_MS * 1_000_000 },
        };
        let mut fds = [PollFd::new(&from, PollFlags::IN)];
        let ready = poll(&mut fds, Some(&wait)).is_ok_and(|n| n > 0)
            && fds[0].revents().contains(PollFlags::IN);
        if !ready {
            if last || fds[0].revents().intersects(PollFlags::HUP | PollFlags::ERR) {
                break;
            }
            continue;
        }
        // A closed pseudo terminal stays readable on macOS, at no bytes a read.
        let n = match from.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let screen = screen.get_or_insert_with(|| {
            let _ = terminal.write_all(make_room.as_bytes());
            Recorder::new(cols)
        });
        let _ = terminal.write_all(&buf[..n]);
        let _ = terminal.flush();
        screen.process(&buf[..n]);
    }
    screen.map(|s| s.lines())
}

/// The emulator, plus the one move pickers make that it doesn't know, to the
/// start of the line N rows up.
struct Recorder {
    parser: vt100::Parser,
    /// An escape sequence whose end hasn't been read yet.
    cut_off: Vec<u8>,
}

impl Recorder {
    fn new(cols: u16) -> Self {
        Self {
            parser: vt100::Parser::new(RECORDED_ROWS, cols, 0),
            cut_off: Vec::new(),
        }
    }

    fn process(&mut self, bytes: &[u8]) {
        let mut input = std::mem::take(&mut self.cut_off);
        input.extend_from_slice(bytes);
        let mut rest = input.as_slice();
        while let Some(at) = rest.iter().position(|b| *b == 0x1b) {
            self.parser.process(&rest[..at]);
            rest = &rest[at..];
            let is_csi = match rest.get(1) {
                Some(kind) => *kind == b'[',
                None => break,
            };
            if !is_csi {
                self.parser.process(&rest[..1]);
                rest = &rest[1..];
                continue;
            }
            let Some(end) = rest[2..].iter().position(|b| (0x40..=0x7e).contains(b)) else {
                break;
            };
            let (sequence, after) = rest.split_at(end + 3);
            if sequence.ends_with(b"F") {
                let mut up = sequence.to_vec();
                up.pop();
                up.extend_from_slice(b"A\r");
                self.parser.process(&up);
            } else {
                self.parser.process(sequence);
            }
            rest = after;
        }
        if rest.first() == Some(&0x1b) {
            self.cut_off = rest.to_vec();
        } else {
            self.parser.process(rest);
        }
    }

    fn lines(&self) -> Vec<String> {
        lines_of(&self.parser)
    }
}

fn lines_of(parser: &vt100::Parser) -> Vec<String> {
    let cols = parser.screen().size().1;
    let rows = parser.screen().rows_formatted(0, cols);
    let mut lines: Vec<String> = rows
        .map(|row| spaces_for_moves(&String::from_utf8_lossy(&row)))
        .collect();
    let blank = |l: &String| super::doc::plain(l).trim().is_empty();
    while lines.last().is_some_and(blank) {
        lines.pop();
    }
    let lead = lines.iter().take_while(|l| blank(l)).count();
    lines.drain(..lead);
    lines
}

/// The emulator writes a run of untouched cells as a cursor move, which says
/// nothing once the line is drawn somewhere else.
fn spaces_for_moves(row: &str) -> String {
    let mut out = String::with_capacity(row.len());
    let mut rest = row;
    while let Some(at) = rest.find("\x1b[") {
        out.push_str(&rest[..at]);
        let body = &rest[at + 2..];
        let Some(end) = body.find(|c: char| ('@'..='~').contains(&c)) else {
            return out;
        };
        let (args, kind) = (&body[..end], &body[end..=end]);
        match kind {
            "C" => out.push_str(&" ".repeat(args.parse().unwrap_or(1))),
            "m" => out.push_str(&rest[at..at + 2 + end + 1]),
            _ => {}
        }
        rest = &body[end + 1..];
    }
    out.push_str(rest);
    if out.contains("\x1b[") {
        out.push_str("\x1b[0m");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_picker_erases_is_not_kept() {
        let mut recorder = Recorder::new(40);
        recorder.process(b"\r\n  pick one\r\n  > a\r\n    b\r\n\x1b[");
        recorder.process(b"3F\x1b[J  \x1b[32mchose a\x1b[0m   ok\r\n");
        let lines = recorder.lines();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(super::super::doc::plain(&lines[0]), "  chose a   ok");
        assert!(lines[0].contains("\x1b[32m"));
    }
}
