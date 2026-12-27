//! The harness's own screen, which holds the whole conversation and scrolls,
//! folds, and searches it.
//!
//! The terminal's alternate screen is held for the whole session. A
//! [`Screen`] outlives the per-turn [`Live`](crate::live) layouts that draw
//! it, since the conversation, and where in it the reader is, must too.

pub(crate) mod behind;
#[cfg(unix)]
mod capture;
pub(crate) mod doc;
pub(crate) mod guard;
pub(crate) mod help;
#[cfg(unix)]
mod logs;
pub(crate) mod pictures;
mod writing;

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use harness_agent::{AgentEvent, LaneStatus};
use harness_store::{ChildSession, HistoryError, HistoryStore};
use tokio::sync::watch;

use crate::theme::Ui;
use doc::{Activity, AgentLink, Detail, Doc, ItemId, News, Row, Still};
pub(crate) use writing::Writing;

/// Alternate screen, with clicks, drags, and the wheel reported to us.
const ENTER: &str = "\x1b[?1049h\x1b[?1002h\x1b[?1006h";
/// The scrolling region is reset first. That moves the cursor, which has to
/// happen before the one from the other screen comes back.
const LEAVE: &str = "\x1b[r\x1b[?1006l\x1b[?1002l\x1b[?1049l";
const RESTORE: &str = "\x1b[?2004l\x1b[?25h";
pub(crate) const MOUSE_OFF: &str = "\x1b[?1006l\x1b[?1002l";

const WHEEL_ROWS: isize = 3;

/// How far a drag held at the window's edge scrolls at a time.
const DRAG_ROWS: isize = 2;

/// Two clicks on one cell closer together than this are a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// How often to look for news from agents, whose messages are stored without
/// any event reaching this conversation.
const AGENT_NEWS: Duration = Duration::from_millis(400);

/// How much of a thought shows while it is being written, when thoughts are
/// otherwise folded.
const THOUGHT_TAIL_ROWS: usize = 6;

thread_local! {
    static CURRENT: RefCell<Option<Rc<RefCell<Screen>>>> = const { RefCell::new(None) };
}

pub(crate) fn current() -> Option<Rc<RefCell<Screen>>> {
    CURRENT.with(|c| c.borrow().clone())
}

/// Gives the terminal back when the session ends, however it ends.
pub(crate) struct Session(());

impl Session {
    /// `notices` were printed under the opening and have to be seen here too.
    pub(crate) fn open(
        ui: &Ui,
        store: &Arc<HistoryStore>,
        session: &str,
        opening: &str,
        notices: Vec<String>,
    ) -> Self {
        let mut screen = Screen::new(ui.clone(), store.clone(), session, opening);
        if !notices.is_empty() {
            screen.doc().note_again(notices);
        }
        #[cfg(unix)]
        {
            use std::io::IsTerminal;
            if std::io::stderr().is_terminal() {
                screen.takes_stderr = true;
                match logs::Logs::begin() {
                    Ok(logs) => screen.logs = Some(logs),
                    Err(e) => screen.warn(&format!("warnings may be drawn over the screen: {e}")),
                }
            }
            if let Ok(out) = rustix::io::fcntl_dupfd_cloexec(rustix::stdio::stdout(), 3) {
                let _ = TERMINAL.set(out.into());
            }
        }
        CURRENT.with(|c| *c.borrow_mut() = Some(Rc::new(RefCell::new(screen))));
        leave_before_panicking();
        #[cfg(unix)]
        leave_when_killed();
        guard::begin();
        let mut out = std::io::stdout();
        let _ = write!(out, "{ENTER}\x1b[2J\x1b[H");
        let _ = out.flush();
        hand_over(String::new());
        Self(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        take_back();
        let Some(screen) = CURRENT.with(|c| c.borrow_mut().take()) else {
            return;
        };
        #[cfg(unix)]
        logs::end();
        let mut out = std::io::stdout();
        let _ = write!(out, "{}{RESTORE}", leave());
        let mut screen = screen.borrow_mut();
        for row in screen.parting_rows() {
            let _ = writeln!(out, "{row}");
        }
        let _ = out.flush();
        guard::end();
    }
}

/// The terminal itself, whatever stdout is at the moment.
#[cfg(unix)]
static TERMINAL: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();

/// Whether the terminal shows its own scrollback for now (see
/// [`Screen::step_out`]). Asked by whoever ends the program, from any thread.
static STEPPED_OUT: AtomicBool = AtomicBool::new(false);

/// Leaving twice would move the cursor back over what was printed since.
fn leave() -> &'static str {
    match STEPPED_OUT.load(Ordering::Relaxed) {
        true => "",
        false => LEAVE,
    }
}

/// Counts the Ctrl-Cs that arrive as a signal. One listener gets each of them
/// and either passes it on through here or ends the program. If the command
/// listened for itself, it could be done with the signal, and gone, before the
/// other had looked whether anyone wanted it.
static INTERRUPTS: LazyLock<watch::Sender<u64>> = LazyLock::new(|| watch::Sender::new(0));

/// Whether that listener is there, which it only is on the harness's own screen.
static PASSES_INTERRUPTS: AtomicBool = AtomicBool::new(false);

/// Held by a command that has its own use for Ctrl-C. During any other one it
/// ends the program, as it does outside the harness's own screen.
pub(crate) struct TakesInterrupts(watch::Receiver<u64>);

impl TakesInterrupts {
    pub(crate) fn new() -> Self {
        Self(INTERRUPTS.subscribe())
    }

    pub(crate) async fn next(&mut self) {
        if !PASSES_INTERRUPTS.load(Ordering::Relaxed) {
            if let Err(e) = tokio::signal::ctrl_c().await {
                tracing::warn!("Ctrl-C can't be listened for: {e}");
                std::future::pending::<()>().await;
            }
        } else if self.0.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// False when no command wants it.
fn pass_interrupt() -> bool {
    // Looked at first, since the command may be done with it, and gone, as soon
    // as it is sent.
    let wanted = INTERRUPTS.receiver_count() > 0;
    INTERRUPTS.send_modify(|n| *n += 1);
    wanted
}

/// Being killed runs no destructors, and a shell can't be used from the
/// alternate screen with the mouse still reported to whoever is there.
#[cfg(unix)]
fn leave_when_killed() {
    use tokio::signal::unix::{signal, SignalKind};
    let signals = [
        (SignalKind::terminate(), 143),
        (SignalKind::hangup(), 129),
        (SignalKind::interrupt(), 130),
    ];
    for (kind, code) in signals {
        let Ok(mut killed) = signal(kind) else {
            continue;
        };
        if code == 130 {
            PASSES_INTERRUPTS.store(true, Ordering::Relaxed);
        }
        tokio::spawn(async move {
            loop {
                killed.recv().await;
                if code != 130 || !pass_interrupt() {
                    break;
                }
            }
            give_up_terminal();
            guard::print_now();
            std::process::exit(code);
        });
    }
}

fn give_up_terminal() {
    #[cfg(unix)]
    {
        logs::end();
        // Stdout may be a running command's capture, whose bytes reach the
        // terminal through a thread that stops with the process. Only the
        // terminal itself is sure to get this.
        if let Some(mut terminal) = TERMINAL.get() {
            let _ = write!(terminal, "{}{RESTORE}", leave());
            let _ = crossterm::terminal::disable_raw_mode();
            guard::left();
            return;
        }
    }
    let mut out = std::io::stdout();
    let _ = write!(out, "{}{RESTORE}", leave());
    let _ = out.flush();
    let _ = crossterm::terminal::disable_raw_mode();
    guard::left();
}

/// A panic's message would otherwise be printed on the alternate screen and
/// disappear with it.
fn leave_before_panicking() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let report = std::panic::take_hook();
        let drawing = std::thread::current().id();
        std::panic::set_hook(Box::new(move |info| {
            if std::thread::current().id() == drawing {
                give_up_terminal();
            }
            report(info);
        }));
    });
}

pub(crate) fn hand_over(make_room: String) {
    let Some(screen) = current() else { return };
    let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
    #[cfg(unix)]
    {
        let mut screen = screen.borrow_mut();
        // The rows to clear are on the harness's own screen.
        let make_room = match screen.stepped_out {
            true => String::new(),
            false => format!("{}{MOUSE_OFF}{make_room}", screen.pictures.clear()),
        };
        match capture::Capture::begin(cols, rows, make_room, screen.takes_stderr) {
            Ok(capture) => screen.printing = Some(capture),
            Err(e) => {
                screen.warn(&format!(
                    "what commands print is only in the terminal itself (Ctrl+T): {e}"
                ));
                if !screen.stepped_out {
                    screen.uncaptured = true;
                    let mut out = std::io::stdout();
                    let _ = write!(out, "{LEAVE}\x1b[?25h");
                    let _ = out.flush();
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (screen, cols, rows, make_room);
}

pub(crate) fn take_back() {
    let Some(screen) = current() else { return };
    #[cfg(unix)]
    {
        if std::mem::take(&mut screen.borrow_mut().uncaptured) {
            enter();
        }
        let printing = screen.borrow_mut().printing.take();
        if let Some(lines) = printing.and_then(capture::Capture::end) {
            // Only now, because a terminal may blank the alternate screen when
            // asked for it twice, which would flash before every reply.
            enter();
            if !lines.is_empty() {
                screen.borrow_mut().note(lines);
            }
        }
    }
    screen.borrow_mut().sync();
}

fn enter() {
    if let Some(screen) = current() {
        let mut screen = screen.borrow_mut();
        if screen.stepped_out {
            return;
        }
        screen.pictures.forget();
    }
    let mut out = std::io::stdout();
    let _ = write!(out, "{ENTER}");
    let _ = out.flush();
}

pub(crate) fn lend<T>(run: impl FnOnce() -> T) -> T {
    let Some(screen) = current() else {
        return run();
    };
    take_back();
    let mut out = std::io::stdout();
    let pictures = screen.borrow_mut().pictures.clear();
    let _ = write!(out, "{pictures}{MOUSE_OFF}\x1b[?25h");
    let _ = out.flush();
    let result = run();
    enter();
    hand_over(String::new());
    result
}

struct View {
    doc: Doc,
    session: String,
    title: Option<String>,
    is_help: bool,
    agents: HashMap<ItemId, Vec<AgentLink>>,
    checked: Instant,
    /// Some agent is running, so more of them may show up.
    expects_agents: bool,
}

impl View {
    fn new(ui: Ui, detail: Detail, session: &str, title: Option<String>, root: PathBuf) -> Self {
        Self {
            doc: Doc::new(ui, detail, root),
            session: session.to_string(),
            title,
            is_help: false,
            agents: HashMap::new(),
            checked: Instant::now() - AGENT_NEWS,
            expects_agents: false,
        }
    }

    /// Looking past the last message is enough. Nothing already read changes,
    /// since a rewind goes on in a copy of the session. True when there was more.
    fn sync(&mut self, store: &HistoryStore) -> Result<bool, HistoryError> {
        let last = self.doc.last_seq();
        let news = store.stored_messages_after(&self.session, last)?;
        let any = !news.is_empty();
        for message in news {
            self.doc.append(message);
        }
        Ok(any)
    }

    fn sync_agents(&mut self, store: &HistoryStore) -> Result<(), HistoryError> {
        if self.checked.elapsed() < AGENT_NEWS {
            return Ok(());
        }
        self.checked = Instant::now();
        let tasks = self.doc.agent_tasks();
        if tasks.is_empty() {
            return Ok(());
        }
        let running = crate::endpoint::live_lanes();
        // Agents of a call that returned at once can still be waiting to start.
        self.expects_agents = !running.is_empty();
        if running.is_empty() && !self.has_agent_news(&tasks) {
            return Ok(());
        }
        let mut children: Vec<Agent> = store
            .child_sessions(&self.session)?
            .into_iter()
            .map(|child| Agent::new(child, &running))
            .collect();
        let mut links: HashMap<ItemId, Vec<AgentLink>> = HashMap::new();
        for (call, name, prompt) in tasks {
            let own = children.iter().enumerate();
            let own = own.filter_map(|(n, child)| Some((child.fits(&name, &prompt)?, n)));
            let Some((_, n)) = own.min() else { continue };
            let child = children.remove(n);
            let state = child.state(self.doc.finished(call) || self.doc.is_idle());
            links.entry(call).or_default().push(AgentLink {
                session: child.session.id,
                name: doc::clean(&name),
                messages: child.session.messages,
                state,
            });
        }
        for (call, agents) in links {
            if self.agents.get(&call) != Some(&agents) {
                self.doc.link_agents(call, agents.clone());
                self.agents.insert(call, agents);
            }
        }
        Ok(())
    }

    fn has_agent_news(&self, tasks: &[(ItemId, String, String)]) -> bool {
        let settled = |call: &ItemId| {
            let known = self.agents.get(call);
            let asked = tasks.iter().filter(|(c, _, _)| c == call).count();
            known.is_some_and(|a| {
                a.len() == asked && a.iter().all(|a| ![WORKING, NO_REPLY].contains(&a.state))
            })
        };
        !tasks.iter().all(|(call, _, _)| settled(call))
    }
}

const WORKING: &str = "working";
/// It may only look that way so far.
const NO_REPLY: &str = "no final reply";

/// A session an agent worked in, and what is known about it.
struct Agent {
    session: ChildSession,
    running: bool,
    /// How it ended, once it has.
    record: Option<Result<Record, serde_json::Error>>,
    label: Option<String>,
}

/// The part of an agent's record this screen needs. Records written before a
/// field was added still have these.
#[derive(serde::Deserialize)]
struct Record {
    label: String,
    status: LaneStatus,
}

impl Agent {
    fn new(session: ChildSession, running: &[harness_agent::LiveLaneInfo]) -> Self {
        let lane = running.iter().find(|lane| lane.id == session.id);
        let record = session.record.clone().map(serde_json::from_value::<Record>);
        let label = lane.map(|lane| lane.label.clone());
        let recorded = record.as_ref().and_then(|r| r.as_ref().ok());
        let recorded = recorded.map(|r| r.label.clone());
        Self {
            running: lane.is_some(),
            label: label.or(recorded),
            session,
            record,
        }
    }

    /// `None` when it is some other agent. Otherwise the smaller, the likelier:
    /// what it was asked can begin with what another one was asked in full.
    fn fits(&self, name: &str, prompt: &str) -> Option<(usize, bool)> {
        if self.label.as_ref().is_some_and(|label| label != name) {
            return None;
        }
        let asked = self.session.first_prompt.as_ref();
        let asked = asked.and_then(|m| m.get("content")?.as_str())?.trim_start();
        let rest = asked.strip_prefix(prompt.trim())?;
        Some((rest.len(), self.label.is_none()))
    }

    fn state(&self, over: bool) -> &'static str {
        if self.running {
            return WORKING;
        }
        match &self.record {
            Some(Err(_)) => "its record can't be read",
            Some(Ok(record)) => match record.status {
                LaneStatus::Done => "done",
                LaneStatus::Partial => "stopped early",
                LaneStatus::Failed => "failed",
            },
            None if has_replied(&self.session) => "done",
            None if over => NO_REPLY,
            None => WORKING,
        }
    }
}

fn has_replied(child: &ChildSession) -> bool {
    child.last_message.as_ref().is_some_and(|m| {
        let calls = m.get("tool_calls").and_then(|c| c.as_array());
        m.get("role").and_then(|r| r.as_str()) == Some("assistant")
            && calls.is_none_or(|c| c.is_empty())
    })
}

#[derive(Debug, Clone, PartialEq)]
enum Focus {
    Composer,
    Browse,
    /// `true` when it was opened while writing, which is where Esc goes back.
    Find(String, bool),
}

#[derive(Debug, PartialEq)]
pub(crate) enum Outcome {
    Ignored,
    Handled,
    Copied(String),
    OpenUrl(String),
}

/// Where the attachments of a session are, which its messages name by relative
/// paths.
fn workspace_of(store: &HistoryStore, session: &str) -> PathBuf {
    match store.session_meta(session) {
        Ok(meta) => meta.workspace.into(),
        Err(e) => {
            tracing::warn!("pictures in this conversation can't be found: {e}");
            PathBuf::new()
        }
    }
}

struct Selection {
    /// What it was made on, which stays in the window for as long as it does.
    still: Still,
    /// The row of `still` the window starts at.
    top: usize,
    /// As (row, column), with rows counted in `still`.
    from: (usize, usize),
    to: (usize, usize),
    /// In the window, where the pointer was last.
    pointer: (usize, usize),
    /// The button is still down.
    pressed: bool,
    /// It covers something. A click alone doesn't.
    covers: bool,
    scrolled: bool,
}

impl Selection {
    /// The columns covered in a row of `still`.
    fn columns(&self, row: usize) -> Option<(usize, usize)> {
        let (start, end) = self.ends();
        (start.0..=end.0).contains(&row).then(|| {
            let left = if row == start.0 { start.1 } else { 0 };
            let right = if row == end.0 { end.1 + 1 } else { usize::MAX };
            (left, right)
        })
    }

    fn ends(&self) -> ((usize, usize), (usize, usize)) {
        (self.from.min(self.to), self.from.max(self.to))
    }

    /// Which way a drag held here scrolls. The pointer can't go above the top
    /// row, so being on it has to do, except for a drag that began there.
    fn pull(&self, height: usize) -> isize {
        if !self.pressed {
            0
        } else if self.pointer.0 >= height {
            DRAG_ROWS
        } else if self.pointer.0 == 0 && self.from.0 > self.top {
            -DRAG_ROWS
        } else {
            0
        }
    }

    fn scroll_by(&mut self, rows: isize, height: usize) {
        let furthest = self.still.height().saturating_sub(height);
        let top = self.top.saturating_add_signed(rows).min(furthest);
        self.scrolled |= top != self.top;
        self.top = top;
        self.reach(height);
    }

    /// Extend it to the pointer.
    fn reach(&mut self, height: usize) {
        let row = self.pointer.0.min(height.saturating_sub(1));
        self.to = (self.top + row, self.pointer.1);
        self.covers |= self.to != self.from;
    }

    /// Cover the word, or for a third click the row, that was clicked.
    fn widen(&mut self, clicks: u8) {
        let (row, column) = self.from;
        let Some(line) = self.still.rows(row..row + 1).pop() else {
            return;
        };
        let Some((left, right)) = word_at(&doc::plain(&line.text), column, clicks > 2) else {
            return;
        };
        (self.from, self.to) = ((row, left), (row, right));
        self.covers = true;
    }
}

/// The first and last column of the word at a column, or of the whole line.
fn word_at(line: &str, column: usize, whole: bool) -> Option<(usize, usize)> {
    let mut at = 0;
    let mut word: Option<(usize, usize)> = None;
    for c in line.trim_end().chars() {
        let end = at + unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if c.is_whitespace() && !(whole && word.is_some()) {
            if word.is_some_and(|(_, right)| right >= column) {
                break;
            }
            word = None;
        } else if end > at {
            word = Some((word.map_or(at, |(left, _)| left), end - 1));
        }
        at = end;
    }
    word.filter(|(left, right)| whole || (*left..=*right).contains(&column))
}

pub(crate) struct Screen {
    ui: Ui,
    store: Arc<HistoryStore>,
    /// The conversation, then each agent looked into from there.
    views: Vec<View>,
    focus: Focus,
    pub(crate) writing: Writing,
    /// The window as last drawn, for telling what a click landed on.
    shown: Vec<Row>,
    height: usize,
    below: usize,
    /// Where the rule under the conversation was drawn, and from which column
    /// on it offers help.
    rule_at: std::cell::Cell<(usize, usize)>,
    selection: Option<Selection>,
    /// When and where the last click was, and how many it made in a row.
    clicked: Option<(Instant, (usize, usize), u8)>,
    pub(crate) pictures: pictures::Pictures,
    /// The terminal shows its own scrollback for now.
    stepped_out: bool,
    /// The last thing that went wrong, which is only worth saying once.
    trouble: Option<String>,
    #[cfg(unix)]
    takes_stderr: bool,
    /// A command prints straight into the scrollback, since it can't be captured.
    #[cfg(unix)]
    uncaptured: bool,
    clipboard: Clipboard,
    #[cfg(unix)]
    printing: Option<capture::Capture>,
    #[cfg(unix)]
    logs: Option<logs::Logs>,
}

impl Screen {
    pub(crate) fn new(ui: Ui, store: Arc<HistoryStore>, session: &str, opening: &str) -> Self {
        let mut view = View::new(
            ui.clone(),
            Detail::default(),
            session,
            None,
            workspace_of(&store, session),
        );
        if !opening.trim().is_empty() {
            let lines = opening.trim_end().lines().map(str::to_string);
            view.doc.note(lines.collect());
        }
        let mut screen = Self {
            ui,
            store,
            views: vec![view],
            focus: Focus::Composer,
            writing: Writing::default(),
            shown: Vec::new(),
            height: 0,
            below: 0,
            rule_at: std::cell::Cell::new((usize::MAX, 0)),
            selection: None,
            clicked: None,
            pictures: pictures::Pictures::default(),
            stepped_out: false,
            trouble: None,
            #[cfg(unix)]
            takes_stderr: false,
            #[cfg(unix)]
            uncaptured: false,
            clipboard: Clipboard::default(),
            #[cfg(unix)]
            printing: None,
            #[cfg(unix)]
            logs: None,
        };
        screen.sync();
        screen
    }

    fn view(&mut self) -> &mut View {
        let last = self.views.len() - 1;
        &mut self.views[last]
    }

    fn doc(&mut self) -> &mut Doc {
        &mut self.view().doc
    }

    /// Follow the session the prompt is on now, which `/resume` and `/fork` change.
    pub(crate) fn follow_session(&mut self, session: &str) {
        if self.views[0].session == session {
            return;
        }
        let detail = self.views[0].doc.detail;
        let mut view = View::new(
            self.ui.clone(),
            detail,
            session,
            None,
            workspace_of(&self.store, session),
        );
        view.doc.keep_notes_of(&self.views[0].doc);
        self.views = vec![view];
        self.selection = None;
        self.focus = Focus::Composer;
        self.sync();
    }

    pub(crate) fn set_ui(&mut self, ui: &Ui) {
        self.ui = ui.clone();
        for view in &mut self.views {
            view.doc.set_ui(ui.clone());
        }
    }

    pub(crate) fn show_end(&mut self) {
        self.write_again();
    }

    pub(crate) fn lend_to_picker(&mut self, cols: usize) -> behind::Lent {
        let doc = &mut self.views[0].doc;
        doc.resize(cols, 1);
        let mut rows = pictures::as_text(doc.all_rows());
        rows.push(String::new());
        behind::lend(rows)
    }

    pub(crate) fn note(&mut self, lines: Vec<String>) {
        self.sync();
        self.views[0].doc.note(lines);
    }

    pub(crate) fn sync(&mut self) {
        let store = self.store.clone();
        if let Err((view, e)) = self.sync_views(&store) {
            let session = &self.views[view].session;
            let trouble = format!("the history of session {session} can't be read: {e}");
            self.warn_in(view, &trouble);
        }
        #[cfg(unix)]
        for line in self.logs.iter().flat_map(logs::Logs::take) {
            self.views[0].doc.log(&line);
        }
    }

    /// An error comes with the view whose history it is about.
    fn sync_views(&mut self, store: &HistoryStore) -> Result<(), (usize, HistoryError)> {
        if self.views[0].sync(store).map_err(|e| (0, e))? {
            self.writing.stored();
        }
        let top = self.views.len() - 1;
        if top > 0 {
            let view = &mut self.views[top];
            let running = crate::endpoint::live_lanes();
            let running = running.iter().any(|lane| lane.id == view.session);
            view.doc.set_activity(match running {
                true => Activity::Untold,
                false => Activity::Idle,
            });
            view.sync(store).map_err(|e| (top, e))?;
        }
        self.views[top].sync_agents(store).map_err(|e| (top, e))
    }

    fn warn(&mut self, trouble: &str) {
        self.warn_in(0, trouble);
    }

    fn warn_in(&mut self, view: usize, trouble: &str) {
        if self.trouble.as_deref() != Some(trouble) {
            self.trouble = Some(trouble.to_string());
            let line = format!(
                "  {} {}",
                self.ui.red("⚠"),
                self.ui.cream(&doc::clean(trouble))
            );
            self.views[view].doc.note(vec![line]);
        }
    }

    pub(crate) fn set_turn(&mut self, running: bool) {
        self.views[0].doc.set_activity(match running {
            true => Activity::Told,
            false => Activity::Idle,
        });
    }

    /// What the turn says about a call before its result is stored, which
    /// happens only once every call made with it has one.
    pub(crate) fn track_call(&mut self, event: &AgentEvent) {
        let doc = &mut self.views[0].doc;
        match event {
            AgentEvent::ToolStart {
                call_id, arguments, ..
            } => doc.start_call(call_id, arguments),
            AgentEvent::ToolEnd {
                call_id, result, ..
            } => doc.set_result(call_id, result),
            _ => {}
        }
    }

    /// Whether something can change here with no event to say so.
    pub(crate) fn needs_ticks(&self) -> bool {
        let top = &self.views[self.views.len() - 1];
        self.views.len() > 1
            || top.expects_agents
            || top.agents.values().flatten().any(|a| a.state == WORKING)
    }

    /// `activity` goes under whatever is being written, like a running command's
    /// output or the spinner.
    pub(crate) fn frame(&mut self, cols: usize, rows: usize, activity: Vec<String>) -> Vec<String> {
        let detail = self.views[0].doc.detail;
        guard::follow(&self.views[0].session, detail);
        let mut live = Vec::new();
        if self.views.len() == 1 {
            let thought = match detail {
                Detail::Talk => 0,
                Detail::Steps => THOUGHT_TAIL_ROWS,
                Detail::All => usize::MAX,
            };
            live = self.unstored_rows(cols, thought);
            live.extend(activity);
        }
        let browsing = self.focus != Focus::Composer;
        let doc = self.doc();
        if !browsing {
            doc.cursor = None;
        }
        let reflowed = doc.resize(cols, rows);
        doc.set_live(live);
        if reflowed {
            self.unselect();
        }
        let (mut window, below) = self.doc().window();
        self.below = below;
        // Holding the scroll position isn't enough. A reply's thought folds when
        // the reply is stored, which moves the text under a highlight.
        match &self.selection {
            Some(selection) if selection.covers => {
                window = selection.still.rows(selection.top..selection.top + rows);
                window.resize(rows, Row::default());
            }
            Some(_) => {
                window = std::mem::take(&mut self.shown);
                window.resize(rows, Row::default());
            }
            None => {}
        }
        let mut drawn: Vec<String> = window.iter().map(|r| r.text.clone()).collect();
        self.height = rows;
        if let Some(selection) = self.selection.as_ref().filter(|s| s.covers) {
            for (n, row) in drawn.iter_mut().enumerate() {
                let covered = selection.columns(selection.top + n);
                if let Some((left, right)) = covered.filter(|_| !pictures::is_part(row)) {
                    *row = highlight(row, left, right);
                }
            }
        }
        self.shown = window;
        drawn
    }

    fn unstored_rows(&mut self, cols: usize, thought: usize) -> Vec<String> {
        let mut rows = Vec::new();
        if let Some(asked) = &self.writing.asked {
            rows.push(String::new());
            rows.extend(self.views[0].doc.unsaved_prompt(asked));
        }
        rows.extend(self.writing.rows(&self.ui, cols, thought));
        rows
    }

    pub(crate) fn rule(&self, cols: usize, row: usize) -> String {
        use crate::width::{fit, str_width};
        let ui = &self.ui;
        let top = &self.views[self.views.len() - 1];
        let left = match &top.title {
            Some(title) => format!(" {} ", fit(title, cols / 3)),
            None => String::new(),
        };
        let count = |n: usize, what: &str| {
            let s = if n == 1 { "" } else { "s" };
            format!(" ↓ {n} new {what}{s} ")
        };
        let (news, down) = match top.doc.news() {
            Some(News::Messages(n)) => (true, count(n, "message")),
            Some(News::Steps(n)) => (true, count(n, "step")),
            None if !top.doc.following() && self.below > 0 => {
                (false, format!(" ↓ {} more ", self.below))
            }
            None => (false, String::new()),
        };
        let (detail, help) = match top.is_help {
            true => (String::new(), String::new()),
            false => (format!(" {} ", top.doc.detail.name()), " ? help ".into()),
        };
        let used = [&left, &down, &detail, &help].map(|s| str_width(s));
        let line = cols.saturating_sub(used.iter().sum::<usize>() + 3);
        self.rule_at
            .set((row, cols.saturating_sub(str_width(&help) + 1)));
        // What can be clicked to get to the end stands in the middle.
        let before = (cols / 2)
            .saturating_sub(1 + used[0] + used[1] / 2)
            .min(line);
        let dashes = |n: usize| ui.dim(&"─".repeat(n));
        format!(
            "{}{}{}{}{}{}{}{}{}",
            dashes(1),
            ui.accent(&left),
            dashes(before),
            match news {
                true => format!("\x1b[7m{}\x1b[27m", ui.accent(&down)),
                false => ui.accent(&down),
            },
            dashes(line - before),
            ui.brown(&detail),
            dashes(1),
            ui.dim(&help),
            dashes(1),
        )
    }

    /// What stands in the composer's place while the keys move through the
    /// conversation.
    pub(crate) fn bar(&self, cols: usize) -> Option<Vec<String>> {
        let ui = &self.ui;
        let top = &self.views[self.views.len() - 1];
        let keys = |pairs: &[(&str, &str)]| {
            let pair = |(key, what): &(&str, &str)| format!("{} {}", ui.accent(key), ui.dim(what));
            pairs.iter().map(pair).collect::<Vec<_>>().join("  ")
        };
        let (at, of) = top.doc.matches();
        let line = match &self.focus {
            Focus::Composer => return None,
            Focus::Find(text, _) => {
                let count = match (text.is_empty(), of) {
                    (true, _) => String::new(),
                    (_, 0) => "nothing found".to_string(),
                    _ => format!("{at} of {of}"),
                };
                format!(
                    "{} {}{}  {}",
                    ui.accent("find"),
                    ui.cream(text),
                    "\x1b[7m \x1b[27m",
                    ui.dim(&count)
                )
            }
            Focus::Browse if !top.doc.query().is_empty() => {
                let found = format!("{at} of {of} ");
                let keys = keys(&[("n", "next"), ("N", "previous"), ("esc", "done")]);
                format!("{}{keys}", ui.cream(&found))
            }
            Focus::Browse => {
                let back = if self.views.len() > 1 {
                    "leave"
                } else {
                    "write"
                };
                if top.is_help {
                    return Some(vec![format!(
                        "  {}",
                        keys(&[("↑↓", "scroll"), ("/", "find"), ("esc", "close")])
                    )]);
                }
                keys(&[
                    ("↑↓", "move"),
                    ("enter", "open"),
                    ("[ ]", "questions"),
                    ("/", "find"),
                    ("1 2 3", "detail"),
                    ("r", "raw"),
                    ("y", "copy"),
                    ("?", "help"),
                    ("esc", back),
                ])
            }
        };
        let line = doc::wrap_drawn(&line, cols.saturating_sub(4).max(20));
        Some(line.into_iter().map(|l| format!("  {l}")).collect())
    }

    fn parting_rows(&mut self) -> Vec<String> {
        let (cols, _) = crossterm::terminal::size().unwrap_or((80, 24));
        self.views.truncate(1);
        self.views[0].doc.resize(cols as usize, 1);
        pictures::for_scrollback(self.views[0].doc.unprinted_rows())
    }

    /// Put the conversation in the terminal's own scrollback, where its select,
    /// copy, and find work on all of it. Returns what to write.
    pub(crate) fn step_out(&mut self, cols: usize) -> String {
        self.unselect();
        self.stepped_out = true;
        STEPPED_OUT.store(true, Ordering::Relaxed);
        let mut rows = pictures::for_scrollback(self.doc().unprinted_rows());
        if self.views.len() == 1 {
            rows.extend(self.unstored_rows(cols, 0));
        }
        let mut out = format!("{}{LEAVE}\x1b[?25h", self.pictures.clear());
        for row in rows {
            out.push_str(&format!("\r{row}\x1b[0m\x1b[K\r\n"));
        }
        let hint = "any key goes back · the terminal's own select, copy and find work here";
        let hint = crate::width::fit(hint, cols.saturating_sub(3));
        out.push_str(&format!("\r\n  {}", self.ui.dim(&hint)));
        out
    }

    /// Returns what to write. The hint goes, since the scrollback outlives it.
    pub(crate) fn step_back(&mut self) -> String {
        self.stepped_out = false;
        STEPPED_OUT.store(false, Ordering::Relaxed);
        self.pictures.forget();
        format!("\r\x1b[2K{ENTER}\x1b[?25l")
    }

    pub(crate) fn stepped_out(&self) -> bool {
        self.stepped_out
    }

    /// `typing` is whether the composer has anything in it, or any other use
    /// for the keys that move.
    pub(crate) fn key(&mut self, key: KeyEvent, typing: bool) -> Outcome {
        let outcome = self.press(key, typing);
        self.let_go();
        outcome
    }

    fn press(&mut self, key: KeyEvent, typing: bool) -> Outcome {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        // Copying clears the highlight, which frees the next Ctrl+C to
        // interrupt as usual.
        let copied = match &self.selection {
            Some(selection) if selection.covers && ctrl && key.code == KeyCode::Char('c') => {
                Some(selected(selection))
            }
            _ => None,
        };
        self.end_selection();
        if let Some(text) = copied {
            return Outcome::Copied(text);
        }
        match key.code {
            KeyCode::PageUp => self.page(false),
            KeyCode::PageDown => self.page(true),
            KeyCode::Up if shift => self.doc().scroll_by(-1),
            KeyCode::Down if shift => self.doc().scroll_by(1),
            KeyCode::Home if ctrl => self.doc().scroll_to_start(),
            KeyCode::End if ctrl || (!typing && self.focus == Focus::Composer) => {
                self.doc().scroll_to_end();
            }
            KeyCode::Char('o') if ctrl && !alt => {
                let next = self.doc().detail.next();
                self.doc().set_detail(next);
            }
            KeyCode::F(1) => self.show_help(),
            KeyCode::Char('f') if ctrl && !alt => {
                let writing = self.focus == Focus::Composer;
                self.doc().start_browsing(true);
                self.focus = Focus::Find(String::new(), writing);
            }
            KeyCode::Char('p') if ctrl && !alt => self.question(false),
            KeyCode::Char('n') if ctrl && !alt => self.question(true),
            KeyCode::Char('?') if !typing && !ctrl && !alt && self.focus == Focus::Composer => {
                self.show_help();
            }
            _ if self.focus == Focus::Composer => match key.code {
                KeyCode::Tab if !typing && !ctrl && !alt => {
                    self.focus = Focus::Browse;
                    self.doc().start_browsing(true);
                }
                _ => return Outcome::Ignored,
            },
            code if ctrl || alt => return self.chord(code, ctrl, typing),
            code => return self.browse(code),
        }
        Outcome::Handled
    }

    fn page(&mut self, down: bool) {
        self.doc().scroll_page(down);
        if self.focus == Focus::Browse {
            self.doc().start_browsing(down);
        }
    }

    pub(crate) fn covers_draft(&self) -> bool {
        self.focus != Focus::Composer
    }

    /// Only the find box takes text, and only a line of it, since that is all a
    /// row can match.
    pub(crate) fn paste(&mut self, text: &str) {
        if let Focus::Find(before, _) = &self.focus {
            let line = doc::clean(text.trim().lines().next().unwrap_or_default());
            self.find(format!("{before}{line}"));
        }
    }

    fn find(&mut self, text: String) {
        self.doc().set_query(&text);
        if !self.doc().show_match() {
            self.doc().step_match(false);
        }
        if let Focus::Find(finding, _) = &mut self.focus {
            *finding = text;
        }
    }

    /// Nearly every key pressed with Ctrl or Alt edits the draft or sends it, and
    /// while the draft is covered nobody can see what that would do.
    fn chord(&mut self, code: KeyCode, ctrl: bool, typing: bool) -> Outcome {
        let finding = match &self.focus {
            Focus::Find(text, _) => Some(text.clone()),
            _ => None,
        };
        match (code, finding) {
            (KeyCode::Char('c'), _) if ctrl => return Outcome::Ignored,
            (KeyCode::Char('d'), _) if ctrl && !typing => return Outcome::Ignored,
            // Reading the clipboard ends in paste().
            (KeyCode::Char('v'), Some(_)) if ctrl => return Outcome::Ignored,
            // These watch and stop running agents.
            (KeyCode::Char('0'..='9' | '[' | ']' | 'x') | KeyCode::Left | KeyCode::Right, _)
                if !ctrl =>
            {
                return Outcome::Ignored
            }
            (KeyCode::Char('u'), Some(_)) if ctrl => self.find(String::new()),
            (KeyCode::Char('w'), Some(text)) if ctrl => self.find(without_last_word(&text)),
            (KeyCode::Backspace, Some(text)) => self.find(without_last_word(&text)),
            _ => {}
        }
        Outcome::Handled
    }

    fn browse(&mut self, code: KeyCode) -> Outcome {
        if let Focus::Find(text, writing) = &self.focus {
            let (mut text, writing) = (text.clone(), *writing);
            match code {
                KeyCode::Esc => {
                    self.doc().set_query("");
                    self.focus = match writing {
                        true => Focus::Composer,
                        false => Focus::Browse,
                    };
                    return Outcome::Handled;
                }
                KeyCode::Enter if text.is_empty() => {
                    self.focus = Focus::Browse;
                    return Outcome::Handled;
                }
                KeyCode::Enter => {
                    self.focus = Focus::Browse;
                    return Outcome::Handled;
                }
                KeyCode::Up => self.doc().step_match(false),
                KeyCode::Down => self.doc().step_match(true),
                KeyCode::Backspace => {
                    text.pop();
                    self.find(text);
                }
                KeyCode::Char(c) => {
                    text.push(c);
                    self.find(text);
                }
                _ => {}
            }
            return Outcome::Handled;
        }
        match code {
            KeyCode::Esc if !self.doc().query().is_empty() => self.doc().set_query(""),
            KeyCode::Char('?') => self.show_help(),
            KeyCode::Esc | KeyCode::Char('q') if self.view().is_help => self.leave_help(),
            KeyCode::Up | KeyCode::Char('k') if self.view().is_help => self.doc().scroll_by(-1),
            KeyCode::Down | KeyCode::Char('j') if self.view().is_help => self.doc().scroll_by(1),
            KeyCode::Esc if self.views.len() > 1 => self.leave_agent(),
            KeyCode::Esc | KeyCode::Tab | KeyCode::Char('i' | 'q') => self.write_again(),
            KeyCode::Up | KeyCode::Char('k') => self.doc().step(false),
            KeyCode::Down | KeyCode::Char('j') => self.doc().step(true),
            KeyCode::Left | KeyCode::Char('h') => self.doc().set_open(false),
            KeyCode::Right | KeyCode::Char('l') => self.open(true),
            KeyCode::Enter | KeyCode::Char(' ') => self.open(false),
            KeyCode::Char('[') => self.doc().step_turn(false),
            KeyCode::Char(']') => self.doc().step_turn(true),
            KeyCode::Home | KeyCode::Char('g') => self.doc().step_to_edge(false),
            KeyCode::End | KeyCode::Char('G') => self.doc().step_to_edge(true),
            KeyCode::Char('1') => self.doc().set_detail(Detail::Talk),
            KeyCode::Char('2') => self.doc().set_detail(Detail::Steps),
            KeyCode::Char('3') => self.doc().set_detail(Detail::All),
            KeyCode::Char('/') => self.focus = Focus::Find(String::new(), false),
            KeyCode::Char('n') => self.doc().step_match(true),
            KeyCode::Char('N') => self.doc().step_match(false),
            KeyCode::Char('r') => self.doc().toggle_raw(),
            KeyCode::Char('y') => {
                if let Some(text) = self.doc().copy_text() {
                    return Outcome::Copied(text);
                }
            }
            _ => {}
        }
        Outcome::Handled
    }

    fn question(&mut self, down: bool) {
        self.doc().go_to_question(down);
        if self.focus == Focus::Browse {
            self.doc().start_browsing(false);
        }
    }

    pub(crate) fn show_help(&mut self) {
        if self.view().is_help {
            return;
        }
        let session = self.views[0].session.clone();
        let title = Some("help".into());
        let mut view = View::new(self.ui.clone(), Detail::All, "", title, PathBuf::new());
        view.is_help = true;
        view.doc.note(help::lines(&self.ui, &session));
        view.doc.scroll_to_start();
        self.views.push(view);
        self.focus = Focus::Browse;
    }

    fn leave_help(&mut self) {
        self.views.pop();
        if self.views.len() == 1 {
            self.focus = Focus::Composer;
        }
    }

    pub(crate) fn uncover_draft(&mut self) {
        self.end_selection();
        self.views.truncate(1);
        self.focus = Focus::Composer;
        self.doc().set_query("");
    }

    fn write_again(&mut self) {
        self.uncover_draft();
        self.doc().scroll_to_end();
    }

    fn open(&mut self, only_open: bool) {
        if let Some(agent) = self.doc().agent_at_cursor() {
            self.enter_agent(agent);
        } else if only_open {
            self.doc().set_open(true);
        } else {
            self.doc().toggle();
        }
    }

    fn enter_agent(&mut self, agent: AgentLink) {
        let detail = self.doc().detail;
        let view = View::new(
            self.ui.clone(),
            detail,
            &agent.session,
            Some(format!("agent {}", agent.name)),
            workspace_of(&self.store, &agent.session),
        );
        self.views.push(view);
        self.focus = Focus::Browse;
        self.sync();
        self.doc().start_browsing(true);
    }

    fn leave_agent(&mut self) {
        self.views.pop();
        self.sync();
    }

    pub(crate) fn mouse(&mut self, mouse: MouseEvent) -> Outcome {
        let outcome = self.point(mouse);
        self.let_go();
        outcome
    }

    fn point(&mut self, mouse: MouseEvent) -> Outcome {
        let at = (mouse.row as usize, mouse.column as usize);
        let inside = at.0 < self.height;
        match mouse.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let down = mouse.kind == MouseEventKind::ScrollDown;
                let rows = if down { WHEEL_ROWS } else { -WHEEL_ROWS };
                let height = self.height;
                match self.selection.as_mut().filter(|s| s.pressed) {
                    Some(selection) => {
                        selection.pointer = at;
                        selection.scroll_by(rows, height);
                    }
                    None => {
                        self.end_selection();
                        self.doc().scroll_by(rows);
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.unselect();
                if inside {
                    self.start_selection(at);
                }
                let (rule, help) = self.rule_at.get();
                if at.0 == rule && at.1 >= help && !self.view().is_help {
                    self.show_help();
                } else if at.0 == rule {
                    self.doc().scroll_to_end();
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let height = self.height;
                let Some(selection) = self.selection.as_mut() else {
                    return Outcome::Ignored;
                };
                selection.pointer = at;
                selection.scroll_by(selection.pull(height), height);
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let Some(selection) = self.selection.as_mut() else {
                    return Outcome::Ignored;
                };
                if !selection.pressed {
                    return Outcome::Ignored;
                }
                selection.pressed = false;
                if selection.covers {
                    let text = selected(selection);
                    if !text.trim().is_empty() {
                        return Outcome::Copied(text);
                    }
                } else if selection.pointer == at {
                    self.unselect();
                    if let Some(url) = self
                        .shown
                        .get(at.0)
                        .and_then(|row| doc::web_link(&row.text, at.1))
                    {
                        return Outcome::OpenUrl(url);
                    }
                    // Opening a step scrolls to it, and letting go of the window
                    // afterwards would move it away again.
                    self.click(at.0);
                } else {
                    self.unselect();
                }
            }
            _ => return Outcome::Ignored,
        }
        Outcome::Handled
    }

    pub(crate) fn copy(&mut self, text: &str) {
        self.clipboard.copy(text);
    }

    fn start_selection(&mut self, at: (usize, usize)) {
        let clicks = match self.clicked {
            Some((when, place, clicks)) if place == at && when.elapsed() < DOUBLE_CLICK => {
                clicks.saturating_add(1)
            }
            _ => 1,
        };
        self.clicked = Some((Instant::now(), at, clicks));
        let (still, top) = self.doc().hold();
        let place = (top + at.0, at.1);
        let mut selection = Selection {
            still,
            top,
            from: place,
            to: place,
            pointer: at,
            pressed: true,
            covers: false,
            scrolled: false,
        };
        if clicks > 1 {
            selection.widen(clicks);
        }
        self.selection = Some(selection);
    }

    /// Whether a drag is held where it keeps scrolling, with no event to say so.
    pub(crate) fn drag_pulls(&self) -> bool {
        let pull = self.selection.as_ref().map(|s| s.pull(self.height));
        pull.is_some_and(|rows| rows != 0)
    }

    pub(crate) fn drag_on(&mut self) {
        if !self.drag_pulls() {
            return;
        }
        let height = self.height;
        if let Some(selection) = &mut self.selection {
            selection.scroll_by(selection.pull(height), height);
        }
    }

    pub(crate) fn unselect(&mut self) {
        self.end_selection();
        self.let_go();
    }

    /// The window stays where the selection was scrolled to.
    fn end_selection(&mut self) {
        if let Some(selection) = self.selection.take().filter(|s| s.scrolled) {
            self.doc().rest_at(&selection.still, selection.top);
        }
    }

    fn let_go(&mut self) {
        if self.selection.is_none() {
            for view in &mut self.views {
                view.doc.let_go();
            }
        }
    }

    fn click(&mut self, row: usize) {
        if let Some(asked) = self.shown.get(row).and_then(|r| r.asked) {
            self.doc().go_to(asked);
            return;
        }
        let Some(id) = self.shown.get(row).and_then(|r| r.item) else {
            return;
        };
        self.doc().point_at(id);
        self.open(false);
    }
}

fn selected(selection: &Selection) -> String {
    let (start, end) = selection.ends();
    let rows = selection.still.rows(start.0..end.0 + 1);
    let rows = rows.into_iter().enumerate().filter_map(|(n, row)| {
        let (left, right) = selection.columns(start.0 + n)?;
        let text = pictures::as_text(vec![row.text]).pop()?;
        let text = cells(&doc::plain(&text), left, right);
        Some(text.trim_end().to_string())
    });
    rows.collect::<Vec<_>>().join("\n")
}

fn without_last_word(text: &str) -> String {
    let kept = text.trim_end();
    kept.trim_end_matches(|c: char| !c.is_whitespace()).into()
}

fn cells(text: &str, left: usize, right: usize) -> String {
    let mut at = 0;
    let within = |c: &char| {
        let here = at;
        at += unicode_width::UnicodeWidthChar::width(*c).unwrap_or(0);
        (left..right).contains(&here)
    };
    text.chars().filter(within).collect()
}

/// The row loses its colors while selected, since they can start and end
/// anywhere inside.
fn highlight(row: &str, left: usize, right: usize) -> String {
    let text = doc::plain(row);
    let before = cells(&text, 0, left);
    let inside = cells(&text, left, right);
    let after = cells(&text, right, usize::MAX);
    format!("{before}\x1b[7m{inside}\x1b[27m{after}")
}

#[derive(Default)]
struct Clipboard {
    /// On Linux the program that copied is the one that hands the text over
    /// when it is pasted, for as long as this exists.
    #[cfg(not(test))]
    system: Option<arboard::Clipboard>,
}

impl Clipboard {
    /// Over SSH the clipboard is at the other end, which only the terminal reaches.
    #[cfg(not(test))]
    fn copy(&mut self, text: &str) {
        use base64::Engine;
        if std::env::var_os("SSH_CONNECTION").is_none() {
            if self.system.is_none() {
                self.system = arboard::Clipboard::new().ok();
            }
            let system = self.system.as_mut();
            if system.is_some_and(|c| c.set_text(text).is_ok()) {
                return;
            }
        }
        let encoded = base64::engine::general_purpose::STANDARD.encode(text);
        let mut out = std::io::stdout();
        let _ = write!(out, "\x1b]52;c;{encoded}\x07");
        let _ = out.flush();
    }

    /// Tests copy into here. The real clipboard belongs to whoever runs them,
    /// and a test writing to it would replace what they had copied.
    #[cfg(test)]
    fn copy(&mut self, text: &str) {
        COPIED.with(|copied| *copied.borrow_mut() = Some(text.to_string()));
    }
}

#[cfg(test)]
thread_local! {
    static COPIED: RefCell<Option<String>> = const { RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn copied() -> Option<String> {
    COPIED.with(|copied| copied.borrow().clone())
}

#[cfg(test)]
#[path = "screen_tests.rs"]
mod tests;
