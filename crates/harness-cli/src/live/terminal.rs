//! The terminal plumbing behind the live input box: an RAII guard that owns raw
//! mode and the scroll region, a `\n`→`\r\n` writer for raw mode, the escape
//! sequences that hand the screen to (and reclaim it from) an interactive tool,
//! and the background thread that forwards key/resize/paste events.

use std::cell::RefCell;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::Result;

use super::advance::Advance;
use super::sink::Sink;
use crossterm::event::{self, Event};
use crossterm::terminal;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

/// Owns the terminal for the lifetime of a live session: raw mode, a hidden
/// cursor, and bracketed paste. The scroll region itself is carved by the
/// first paint (`paint::region_transition`), relative to where the cursor is.
///
/// End a session with [`LiveTerminal::restore`], which erases the whole
/// pinned area so none of the session's chrome (meters, divider, completion
/// hint, composer) leaks into the scrollback. Drop is only the safety net for
/// panic/early-return paths — it restores the modes but can't erase the
/// chrome (it doesn't know the layout's extent).
pub(super) struct LiveTerminal {
    pub(super) cols: u16,
    pub(super) rows: u16,
    /// Whether the terminal takes decorations (title/bell) — false when output
    /// isn't a TTY, or under `NO_COLOR` / `TERM=dumb`. Teardown restores the
    /// bare workspace title only when we were allowed to set one.
    decorates: bool,
    /// Set by [`LiveTerminal::restore`] so Drop doesn't tear down twice.
    restored: bool,
}

/// Whether the terminal speaks the kitty keyboard protocol, probed **once
/// per process**. The probe writes a query and waits up to two seconds for
/// the reply; a terminal that never answers (Apple Terminal, a plain pty)
/// would otherwise cost that wait every time the composer starts — every
/// prompt, every command. Terminals known not to answer skip the probe.
fn keyboard_enhancement_supported() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let program = std::env::var("TERM_PROGRAM").unwrap_or_default();
        if program == "Apple_Terminal" {
            return false;
        }
        terminal::supports_keyboard_enhancement().unwrap_or(false)
    })
}

/// Whether the terminal takes the flags, and whether it has them now. Each of
/// its two screens keeps its own, so they come off before leaving either.
static KEYS_TAKEN: AtomicBool = AtomicBool::new(false);
static KEYS_PUSHED: AtomicBool = AtomicBool::new(false);

/// Ask for modified keys to be told apart. Returns what to write.
pub(super) fn push_keys() -> &'static str {
    if KEYS_TAKEN.load(Ordering::Relaxed) && !KEYS_PUSHED.swap(true, Ordering::Relaxed) {
        "\x1b[>1u"
    } else {
        ""
    }
}

pub(super) fn pop_keys() -> &'static str {
    match KEYS_PUSHED.swap(false, Ordering::Relaxed) {
        true => "\x1b[<1u",
        false => "",
    }
}

impl LiveTerminal {
    pub(super) fn new(decorates: bool) -> Result<Self> {
        crate::screen::take_back();
        terminal::enable_raw_mode()?;
        let (cols, rows) = terminal::size().unwrap_or((80, 24));
        // Ask the terminal to disambiguate modified keys (the kitty keyboard
        // protocol) so Shift+Enter is reported distinctly from Enter. Harmless
        // and skipped where unsupported — Alt+Enter / Ctrl-J still add a newline.
        KEYS_TAKEN.store(keyboard_enhancement_supported(), Ordering::Relaxed);
        let stepped_out = crate::screen::current().is_some_and(|s| s.borrow().stepped_out());
        let mut out = io::stdout();
        // Hide the cursor and enable bracketed paste (so a drag-dropped path
        // arrives as one atomic `Event::Paste` instead of a fragile burst of
        // keystrokes). The scroll region is *not* carved here: the cursor is
        // left exactly where cooked mode put it (right under the banner, the
        // echoed prompt, or a command's output), and the first paint reserves
        // the pinned rows relative to that spot — scrolling the conversation
        // only as far as it must (see `paint::region_transition`). Parking the
        // cursor at the bottom here used to open a void of blank rows between
        // the conversation and the pinned area after every turn.
        if !stepped_out {
            let _ = write!(out, "{}", push_keys());
        }
        let _ = write!(out, "\x1b[?25l\x1b[?2004h");
        let _ = out.flush();
        Ok(Self {
            cols,
            rows,
            decorates,
            restored: false,
        })
    }

    /// Hand the screen back to cooked mode cleanly: pop the keyboard flags,
    /// emit [`teardown_sequence`] (erase the whole pinned area, park the
    /// cursor just below the conversation), and leave raw mode. `region_bottom`
    /// is the live state's tracked layout extent — chrome painted below it is
    /// ephemeral UI and must never survive into the scrollback (the next
    /// cooked print, e.g. the echoed submission, continues right where the
    /// conversation left off).
    pub(super) fn restore(mut self, region_bottom: u16) {
        self.restored = true;
        let _ = write!(io::stdout(), "{}", pop_keys());
        if crate::screen::current().is_some() {
            // The frame stays up, since the next one usually replaces it before
            // anything else is printed.
            let _ = terminal::disable_raw_mode();
            crate::screen::hand_over(suspend_sequence(region_bottom, self.rows));
            return;
        }
        let mut out = io::stdout();
        let _ = write!(out, "{}", teardown_sequence(region_bottom, self.rows));
        // Leave the tab named after the workspace, with none of our status
        // marks — the session no longer owns the screen.
        if self.decorates {
            let _ = write!(out, "{}", title_sequence(&workspace_name()));
        }
        let _ = out.flush();
        let _ = terminal::disable_raw_mode();
    }
}

impl Drop for LiveTerminal {
    fn drop(&mut self) {
        // Safety net only — the owning loops end with `restore`, which erases
        // the chrome too. This path (panic, early error) restores the modes,
        // clears the composer row, and drops to a fresh bottom line.
        if self.restored {
            return;
        }
        let _ = write!(io::stdout(), "{}", pop_keys());
        let mut out = io::stdout();
        let _ = write!(
            out,
            "\x1b[?2004l\x1b[r\x1b[{};1H\x1b[2K\x1b[?25h\r\n",
            self.rows
        );
        if self.decorates {
            let _ = write!(out, "{}", title_sequence(&workspace_name()));
        }
        let _ = out.flush();
        let _ = terminal::disable_raw_mode();
    }
}

/// Escape sequence for the live→cooked hand-off: disable bracketed paste,
/// then hand the screen back exactly the way the picker hand-off does —
/// reset the scroll region, **erase every reserved row** (so the meters,
/// divider, completion hint, and composer never enter the scrollback), and
/// leave the shown cursor where the conversation ended.
pub(super) fn teardown_sequence(region_bottom: u16, rows: u16) -> String {
    format!("\x1b[?2004l{}", suspend_sequence(region_bottom, rows))
}

/// The terminal bell. Rung when a turn ends or a prompt starts waiting — the
/// two moments a user who looked away needs to come back for.
pub(super) const BELL: &str = "\x07";

/// What the terminal title should say about the session right now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum TitleState {
    /// Waiting for you to type.
    Idle,
    /// A turn is running; the char is the current braille spinner frame.
    Working(char),
    /// An approval or `ask_user_question` prompt is waiting on you.
    Waiting,
}

/// Wrap `text` in an OSC 0 sequence (sets both the window title and the icon
/// name — the widely-supported spelling).
pub(super) fn title_sequence(text: &str) -> String {
    format!("\x1b]0;{text}\x07")
}

/// The window title for a session state: `🐂 > repo` idle, `🐂 ⠋ repo` while a
/// turn runs, `🐂 ! repo` while something waits on the user. The ox leads so a
/// row of tabs is scannable, and the workspace name comes last (where a
/// truncated tab still shows the most-specific part).
pub(super) fn window_title(state: TitleState, workspace: &str) -> String {
    match state {
        TitleState::Idle => format!("🐂 > {workspace}"),
        TitleState::Working(frame) => format!("🐂 {frame} {workspace}"),
        TitleState::Waiting => format!("🐂 ! {workspace}"),
    }
}

/// The workspace's display name for the title: the current directory's
/// basename, or `oxen-harness` when there isn't one (a deleted cwd, `/`).
pub(super) fn workspace_name() -> String {
    std::env::current_dir()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "oxen-harness".to_string())
}

/// The last row usable for scrolling output (the composer sits below it).
pub(super) fn region_bottom(rows: u16) -> u16 {
    rows.saturating_sub(1).max(1)
}

/// A `Write` adapter that rewrites bare `\n` as `\r\n`, which raw mode requires
/// to avoid stair-stepped output. `MarkdownStream` writes through this.
///
/// It also reports every byte to the region's row tracker, so the layout can
/// follow the output cursor down (see [`Advance`]).
pub(super) struct CrlfWriter {
    out: Sink,
    advance: Advance,
}

impl CrlfWriter {
    pub(super) fn tracked(out: Sink, advance: Advance) -> Self {
        Self { out, advance }
    }
}

impl Write for CrlfWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // Translate into one buffer and emit it with a single write, so the
        // rewritten chunk can't interleave with another writer's output.
        let mut translated = Vec::with_capacity(buf.len() + 8);
        for (i, &b) in buf.iter().enumerate() {
            if b == b'\n' && (i == 0 || buf[i - 1] != b'\r') {
                translated.push(b'\r');
            }
            translated.push(b);
        }
        self.out.write_all(&translated)?;
        self.advance.note(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// The output cursor's row (1-based), asked of the terminal with a
/// cursor-position report — or `None` when there is no terminal to ask, or
/// one that once failed to answer (a terminal that never replies would
/// otherwise cost the query's two-second wait every time).
///
/// Call it in raw mode while nothing else reads the input stream (the
/// forwarding thread not yet spawned, or paused for a picker): the reply
/// arrives on stdin, and a concurrent reader would race for it.
pub(super) fn probe_cursor_row() -> Option<u16> {
    use std::io::IsTerminal;
    static BROKEN: AtomicBool = AtomicBool::new(false);
    if BROKEN.load(Ordering::Relaxed) || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return None;
    }
    match crossterm::cursor::position() {
        Ok((_, row)) => Some(row.saturating_add(1)),
        Err(_) => {
            BROKEN.store(true, Ordering::Relaxed);
            None
        }
    }
}

/// Escape sequence that hands a clean screen to an interactive tool: reset the
/// scroll region, then **clear the whole reserved input area** (every row below
/// `region_bottom` — the box, divider, spacer, and queue, not just one row) so
/// no stale input UI lingers above the tool's output. The cursor is parked just
/// below the conversation (and shown) so the tool draws in natural reading order.
pub(super) fn suspend_sequence(region_bottom: u16, rows: u16) -> String {
    // The output cursor sits inside the region, right after the last line of
    // conversation — that is exactly where the next cooked-mode print (the
    // echoed prompt, a picker's first frame) belongs, so it is saved across
    // the reset (`\x1b[r` homes the cursor) and the row clears, then restored.
    let mut seq = String::from("\x1b7\x1b[r");
    for r in region_bottom.saturating_add(1)..=rows {
        seq.push_str(&format!("\x1b[{r};1H\x1b[2K"));
    }
    seq.push_str("\x1b8\x1b[?25h");
    seq
}

/// Escape sequence that takes the screen back after an interactive tool
/// finishes: hide the cursor again. The scroll region is re-carved by the
/// forced repaint that follows, relative to wherever the tool left the cursor
/// (its last line of output), so the layout resumes right under it.
pub(super) fn resume_sequence() -> String {
    "\x1b[?25l".to_string()
}

thread_local! {
    /// Input one composer's reader took in but nobody handled before it was
    /// torn down, held for the next composer. A turn and the idle prompt each
    /// have their own reader, and people keep typing through the hand-off.
    /// Thread-local because every composer runs on the REPL's own thread.
    static UNREAD: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
}

/// End the input thread and keep what it read that nobody handled, so typing
/// across the hand-off lands in the next composer.
pub(super) fn end_input(
    stop: &AtomicBool,
    handle: JoinHandle<()>,
    mut rx: UnboundedReceiver<Event>,
) {
    stop.store(true, Ordering::Relaxed);
    // The thread only polls and forwards; if it panicked there is nothing more
    // to collect than what it already sent.
    let _ = handle.join();
    UNREAD.with_borrow_mut(|unread| {
        while let Ok(event) = rx.try_recv() {
            // A click or a resize was about the screen being torn down.
            if matches!(event, Event::Key(_) | Event::Paste(_)) {
                unread.push(event);
            }
        }
    });
}

/// Spawn a thread that polls for terminal events and forwards them, after any
/// the last reader left unhandled. It never writes to the terminal. `stop` ends it; while `paused`, it yields the event
/// stream (so an interactive tool can read keys itself).
pub(super) fn spawn_input(
    stop: &Arc<AtomicBool>,
    paused: &Arc<AtomicBool>,
) -> (UnboundedReceiver<Event>, JoinHandle<()>) {
    let (tx, rx): (UnboundedSender<Event>, UnboundedReceiver<Event>) = mpsc::unbounded_channel();
    for event in UNREAD.take() {
        // `rx` is still in hand, so the channel can't be closed.
        let _ = tx.send(event);
    }
    let stop = stop.clone();
    let paused = paused.clone();
    let handle = thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            if paused.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            match event::poll(Duration::from_millis(100)) {
                Ok(true) => match event::read() {
                    Ok(ev @ Event::Key(_))
                    | Ok(ev @ Event::Mouse(_))
                    | Ok(ev @ Event::Resize(_, _))
                    | Ok(ev @ Event::Paste(_)) => {
                        if tx.send(ev).is_err() {
                            break;
                        }
                    }
                    _ => {}
                },
                Ok(false) => {}
                Err(_) => break,
            }
        }
    });
    (rx, handle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_through_a_hand_off_reaches_the_next_reader_once() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let key = |c| Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        // Paused, so neither thread touches the test runner's own terminal.
        let paused = Arc::new(AtomicBool::new(true));
        let stopped = Arc::new(AtomicBool::new(true));

        let (tx, rx) = mpsc::unbounded_channel();
        for event in [
            key('h'),
            Event::Resize(80, 24),
            Event::Paste("i there".into()),
        ] {
            tx.send(event).unwrap();
        }
        end_input(&stopped, thread::spawn(|| {}), rx);

        let (mut next, handle) = spawn_input(&stopped, &paused);
        assert_eq!(next.try_recv().unwrap(), key('h'));
        assert_eq!(next.try_recv().unwrap(), Event::Paste("i there".into()));
        assert!(next.try_recv().is_err(), "the resize is dropped");
        end_input(&stopped, handle, next);

        let (mut last, handle) = spawn_input(&stopped, &paused);
        assert!(last.try_recv().is_err(), "handled input is not replayed");
        end_input(&stopped, handle, last);
    }

    #[test]
    fn suspend_sequence_clears_the_whole_reserved_area_for_the_picker() {
        // region_bottom 20, rows 24 → the input area is rows 21..=24.
        let seq = suspend_sequence(20, 24);
        // The scroll region must be reset before anything else so the picker
        // isn't confined to the old region.
        assert!(
            seq.starts_with("\x1b7\x1b[r"),
            "region reset must come first (after saving the cursor): {seq:?}"
        );
        // Every reserved row below region_bottom is cleared (not just one), so a
        // stale multi-row input box can't linger above the tool's output.
        for r in 21..=24 {
            assert!(
                seq.contains(&format!("\x1b[{r};1H\x1b[2K")),
                "must clear reserved row {r}: {seq:?}"
            );
        }
        // The cursor is shown, back where the conversation ended: saved before
        // the reset (which homes it) and the row clears, restored after them.
        assert!(seq.contains("\x1b[?25h"), "must show the cursor: {seq:?}");
        assert!(
            seq.starts_with("\x1b7\x1b[r"),
            "must save the cursor before the reset: {seq:?}"
        );
        assert!(
            seq.ends_with("\x1b8\x1b[?25h"),
            "must restore the cursor after the clears: {seq:?}"
        );
    }

    #[test]
    fn suspend_leaves_the_cursor_right_after_the_conversation() {
        // A short conversation on a tall screen: the cursor sits at row 6,
        // well above the pinned area. Suspending must not drag it down to the
        // freed rows — the next cooked print belongs right under the output.
        let mut parser = vt100::Parser::new(24, 40, 0);
        parser.process(b"\x1b[1;20r\x1b[5;1Hlast line\r\n");
        // Pinned rows are painted under save/restore, as `paint` does.
        parser.process(b"\x1b7\x1b[21;1Hchrome row\x1b[24;1Hcomposer\x1b8");
        parser.process(suspend_sequence(20, 24).as_bytes());
        assert_eq!(parser.screen().cursor_position(), (5, 0));
        let text: Vec<String> = (0..24)
            .map(|r| parser.screen().contents_between(r, 0, r, 40))
            .collect();
        assert!(text[4].starts_with("last line"), "{text:?}");
        assert!(
            text[20].trim().is_empty() && text[23].trim().is_empty(),
            "{text:?}"
        );
    }

    #[test]
    fn resume_sequence_hides_the_cursor_and_moves_nothing() {
        // The forced repaint after a reclaim carves the region relative to
        // where the tool left the cursor; resuming must not move it.
        let seq = resume_sequence();
        assert_eq!(seq, "\x1b[?25l");
    }

    #[test]
    fn window_titles_mark_the_session_state() {
        assert_eq!(window_title(TitleState::Idle, "repo"), "🐂 > repo");
        assert_eq!(window_title(TitleState::Working('⠙'), "repo"), "🐂 ⠙ repo");
        assert_eq!(window_title(TitleState::Waiting, "repo"), "🐂 ! repo");
        // OSC 0 with a BEL terminator — the portable spelling.
        assert_eq!(title_sequence("🐂 > repo"), "\x1b]0;🐂 > repo\x07");
        // The workspace name is a basename, never a whole path.
        assert!(!workspace_name().contains(std::path::MAIN_SEPARATOR));
    }

    #[test]
    fn suspend_sequence_handles_a_tiny_terminal() {
        // A 1-row terminal must not underflow when computing the region bottom.
        let _ = suspend_sequence(0, 1);
    }
}
