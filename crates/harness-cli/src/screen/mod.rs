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
pub(crate) mod help;
#[cfg(unix)]
mod logs;
mod writing;

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Write;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use harness_store::{ChildSession, HistoryStore};

use crate::theme::Ui;
use doc::{AgentLink, Detail, Doc, ItemId, News, Row};
pub(crate) use writing::Writing;

/// Alternate screen, with clicks, drags, and the wheel reported to us.
const ENTER: &str = "\x1b[?1049h\x1b[?1002h\x1b[?1006h";
const LEAVE: &str = "\x1b[?1006l\x1b[?1002l\x1b[?1049l";
pub(crate) const MOUSE_OFF: &str = "\x1b[?1006l\x1b[?1002l";

const WHEEL_ROWS: isize = 3;

/// How often to look for news from agents, whose messages are stored without
/// any event reaching this conversation.
const AGENT_NEWS: Duration = Duration::from_millis(400);

/// How much of a thought shows while it is being written, when thoughts are
/// otherwise folded.
const THOUGHT_TAIL_ROWS: usize = 6;

thread_local! {
    static CURRENT: RefCell<Option<Rc<RefCell<Screen>>>> = const { RefCell::new(None) };
}

/// The screen this session draws on, when it has its own.
pub(crate) fn current() -> Option<Rc<RefCell<Screen>>> {
    CURRENT.with(|c| c.borrow().clone())
}

/// Gives the terminal back when the session ends, however it ends.
pub(crate) struct Session(());

impl Session {
    /// Take the terminal over. `opening` stands above the first message.
    pub(crate) fn open(ui: &Ui, store: &Arc<HistoryStore>, session: &str, opening: &str) -> Self {
        let mut screen = Screen::new(ui.clone(), store.clone(), session, opening);
        #[cfg(unix)]
        {
            screen.logs = logs::Logs::begin().ok();
            if let Ok(out) = rustix::io::fcntl_dupfd_cloexec(rustix::stdio::stdout(), 3) {
                let _ = TERMINAL.set(out.into());
            }
        }
        CURRENT.with(|c| *c.borrow_mut() = Some(Rc::new(RefCell::new(screen))));
        leave_before_panicking();
        #[cfg(unix)]
        leave_when_killed();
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
        let _ = write!(out, "{LEAVE}");
        let mut screen = screen.borrow_mut();
        for row in screen.parting_rows() {
            let _ = writeln!(out, "{row}");
        }
        let _ = out.flush();
    }
}

/// The terminal itself, whatever stdout is at the moment.
#[cfg(unix)]
static TERMINAL: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();

static INTERRUPTS_TAKEN: AtomicBool = AtomicBool::new(false);

/// Held by a command that has its own use for Ctrl-C. During any other one it
/// ends the program, as it does outside the harness's own screen.
pub(crate) struct TakesInterrupts(());

impl TakesInterrupts {
    pub(crate) fn new() -> Self {
        INTERRUPTS_TAKEN.store(true, Ordering::Relaxed);
        Self(())
    }
}

pub(crate) fn interrupts_taken() -> bool {
    INTERRUPTS_TAKEN.load(Ordering::Relaxed)
}

impl Drop for TakesInterrupts {
    fn drop(&mut self) {
        INTERRUPTS_TAKEN.store(false, Ordering::Relaxed);
    }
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
        tokio::spawn(async move {
            loop {
                killed.recv().await;
                if code != 130 || !interrupts_taken() {
                    break;
                }
            }
            give_up_terminal();
            std::process::exit(code);
        });
    }
}

fn give_up_terminal() {
    const RESTORE: &str = "\x1b[r\x1b[?2004l\x1b[?25h";
    #[cfg(unix)]
    {
        logs::end();
        // Stdout may be a running command's capture, whose bytes reach the
        // terminal through a thread that stops with the process, so this writes
        // to the terminal itself.
        if let Some(mut terminal) = TERMINAL.get() {
            let _ = write!(terminal, "{LEAVE}{RESTORE}");
            let _ = crossterm::terminal::disable_raw_mode();
            return;
        }
    }
    let mut out = std::io::stdout();
    let _ = write!(out, "{LEAVE}{RESTORE}");
    let _ = out.flush();
    let _ = crossterm::terminal::disable_raw_mode();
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

/// Let whatever runs next print to the terminal, after the conversation.
/// `make_room` readies the terminal for it, once it prints something.
pub(crate) fn hand_over(make_room: String) {
    let Some(screen) = current() else { return };
    let (cols, rows) = crossterm::terminal::size().unwrap_or((80, 24));
    #[cfg(unix)]
    {
        let make_room = format!("{MOUSE_OFF}{make_room}");
        screen.borrow_mut().printing = capture::Capture::begin(cols, rows, make_room).ok();
    }
    #[cfg(not(unix))]
    let _ = (screen, cols, rows, make_room);
}

/// Take the terminal back, keeping what was printed as part of the conversation.
pub(crate) fn take_back() {
    let Some(screen) = current() else { return };
    #[cfg(unix)]
    {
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
    let mut out = std::io::stdout();
    let _ = write!(out, "{ENTER}");
    let _ = out.flush();
}

/// Run something that needs the terminal itself, like an editor.
pub(crate) fn lend<T>(run: impl FnOnce() -> T) -> T {
    if current().is_none() {
        return run();
    }
    take_back();
    let mut out = std::io::stdout();
    let _ = write!(out, "{MOUSE_OFF}\x1b[?25h");
    let _ = out.flush();
    let result = run();
    enter();
    hand_over(String::new());
    result
}

/// One conversation being looked at.
struct View {
    doc: Doc,
    session: String,
    title: Option<String>,
    is_help: bool,
    agents: HashMap<ItemId, Vec<AgentLink>>,
    checked: Instant,
}

impl View {
    fn new(ui: Ui, detail: Detail, session: &str, title: Option<String>) -> Self {
        Self {
            doc: Doc::new(ui, detail),
            session: session.to_string(),
            title,
            is_help: false,
            agents: HashMap::new(),
            checked: Instant::now() - AGENT_NEWS,
        }
    }

    /// Bring in what was stored since the last look. Returns whether anything
    /// was. A rewind takes messages away, and then the whole thing is reread.
    fn sync(&mut self, store: &HistoryStore) -> bool {
        let last = self.doc.last_seq();
        let Ok(mut news) = store.stored_messages_after(&self.session, last - 1) else {
            return false;
        };
        if last >= 0 {
            if !news.first().is_some_and(|m| self.doc.ends_with(m)) {
                let Ok(all) = store.stored_messages_after(&self.session, -1) else {
                    return false;
                };
                self.doc.reload(all);
                self.agents.clear();
                self.checked = Instant::now() - AGENT_NEWS;
                return true;
            }
            news.remove(0);
        }
        let any = !news.is_empty();
        for message in news {
            self.doc.append(message);
        }
        if let Ok(Some(through)) = store.compacted_through(&self.session) {
            self.doc.mark_compacted(through);
        }
        any
    }

    fn sync_agents(&mut self, store: &HistoryStore) {
        if self.checked.elapsed() < AGENT_NEWS {
            return;
        }
        self.checked = Instant::now();
        let tasks = self.doc.agent_tasks();
        if tasks.is_empty() || !self.has_agent_news(&tasks) {
            return;
        }
        let Ok(children) = store.child_sessions(&self.session) else {
            return;
        };
        let mut children: Vec<Option<ChildSession>> = children.into_iter().map(Some).collect();
        let mut links: HashMap<ItemId, Vec<AgentLink>> = HashMap::new();
        for (call, name, prompt) in tasks {
            let child = children
                .iter_mut()
                .find(|c| c.as_ref().is_some_and(|c| was_asked(c, &prompt)))
                .and_then(Option::take);
            let Some(child) = child else { continue };
            let state = if has_replied(&child) {
                "done"
            } else if self.doc.finished(call) {
                "no final reply"
            } else {
                "working"
            };
            links.entry(call).or_default().push(AgentLink {
                session: child.id,
                name,
                messages: child.messages,
                state,
            });
        }
        for (call, agents) in links {
            if self.agents.get(&call) != Some(&agents) {
                self.doc.link_agents(call, agents.clone());
                self.agents.insert(call, agents);
            }
        }
    }

    fn has_agent_news(&self, tasks: &[(ItemId, String, String)]) -> bool {
        let settled = |call: &ItemId| {
            let known = self.agents.get(call);
            known.is_some_and(|a| a.iter().all(|a| a.state == "done"))
        };
        !tasks.iter().all(|(call, _, _)| settled(call))
    }
}

fn was_asked(child: &ChildSession, prompt: &str) -> bool {
    let asked = child.first_prompt.as_ref();
    let asked = asked.and_then(|m| m.get("content")?.as_str());
    asked.is_some_and(|asked| asked.trim_start().starts_with(prompt.trim()))
}

fn has_replied(child: &ChildSession) -> bool {
    child.last_message.as_ref().is_some_and(|m| {
        let calls = m.get("tool_calls").and_then(|c| c.as_array());
        m.get("role").and_then(|r| r.as_str()) == Some("assistant")
            && calls.is_none_or(|c| c.is_empty())
    })
}

/// What the keyboard is for right now.
#[derive(Debug, Clone, PartialEq)]
enum Focus {
    Composer,
    Browse,
    /// `true` when it was opened while writing, which is where Esc goes back.
    Find(String, bool),
}

/// What became of a key or a click.
#[derive(Debug, PartialEq)]
pub(crate) enum Outcome {
    /// Someone else's.
    Ignored,
    Handled,
    Copied(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Selection {
    /// As (row, column) in the window.
    from: (usize, usize),
    to: (usize, usize),
}

impl Selection {
    /// The columns of `row` it covers.
    fn columns(&self, row: usize) -> Option<(usize, usize)> {
        let (start, end) = if self.from <= self.to {
            (self.from, self.to)
        } else {
            (self.to, self.from)
        };
        (start.0..=end.0).contains(&row).then(|| {
            let left = if row == start.0 { start.1 } else { 0 };
            let right = if row == end.0 { end.1 + 1 } else { usize::MAX };
            (left, right)
        })
    }
}

pub(crate) struct Screen {
    ui: Ui,
    store: Arc<HistoryStore>,
    /// The conversation, then each agent looked into from there.
    views: Vec<View>,
    focus: Focus,
    /// What the model is writing, until it is stored.
    pub(crate) writing: Writing,
    /// The window as last drawn, for telling what a click landed on.
    shown: Vec<Row>,
    height: usize,
    below: usize,
    /// Where the rule under the conversation was drawn, and from which column
    /// on it offers help.
    rule_at: std::cell::Cell<(usize, usize)>,
    selection: Option<Selection>,
    dragged: bool,
    clipboard: Clipboard,
    #[cfg(unix)]
    printing: Option<capture::Capture>,
    #[cfg(unix)]
    logs: Option<logs::Logs>,
}

impl Screen {
    pub(crate) fn new(ui: Ui, store: Arc<HistoryStore>, session: &str, opening: &str) -> Self {
        let mut view = View::new(ui.clone(), Detail::default(), session, None);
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
            dragged: false,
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
        let mut view = View::new(self.ui.clone(), detail, session, None);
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

    /// Back to the newest message of the main conversation.
    pub(crate) fn show_end(&mut self) {
        self.write_again();
    }

    /// Let a picker draw the conversation behind it and scroll that.
    pub(crate) fn lend_to_picker(&mut self, cols: usize) -> behind::Lent {
        let doc = &mut self.views[0].doc;
        doc.resize(cols, 1);
        let mut rows = doc.all_rows();
        rows.push(String::new());
        behind::lend(rows)
    }

    pub(crate) fn note(&mut self, lines: Vec<String>) {
        self.sync();
        self.views[0].doc.note(lines);
    }

    pub(crate) fn sync(&mut self) {
        if self.views[0].sync(&self.store) {
            self.writing.stored();
        }
        #[cfg(unix)]
        for line in self.logs.iter().flat_map(logs::Logs::take) {
            self.views[0].doc.log(&line);
        }
        let store = self.store.clone();
        let top = self.views.len() - 1;
        if top > 0 {
            self.views[top].sync(&store);
        }
        self.views[top].sync_agents(&store);
    }

    /// Whether something can change here with no event to say so.
    pub(crate) fn needs_ticks(&self) -> bool {
        let top = &self.views[self.views.len() - 1];
        self.views.len() > 1 || top.agents.values().flatten().any(|a| a.state == "working")
    }

    // --- drawing ------------------------------------------------------------

    /// The rows of the conversation's window. `activity` goes under whatever
    /// is being written, like a running command's output or the spinner.
    pub(crate) fn frame(&mut self, cols: usize, rows: usize, activity: Vec<String>) -> Vec<String> {
        let detail = self.views[0].doc.detail;
        let mut live = Vec::new();
        if self.views.len() == 1 {
            if let Some(asked) = &self.writing.asked {
                live.push(String::new());
                live.extend(self.views[0].doc.unsaved_prompt(asked));
            }
            let thought = match detail {
                Detail::Talk => 0,
                Detail::Steps => THOUGHT_TAIL_ROWS,
                Detail::All => usize::MAX,
            };
            live.extend(self.writing.rows(&self.ui, cols, thought));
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
        if self.selection.is_some() {
            // Holding the scroll position isn't enough. A reply's thought folds
            // when the reply is stored, which moves the text under a highlight.
            window = std::mem::take(&mut self.shown);
            // Rows a shorter window has no room for may be what is highlighted.
            window.resize(rows.max(window.len()), Row::default());
        }
        let mut drawn: Vec<String> = window.iter().take(rows).map(|r| r.text.clone()).collect();
        self.height = rows;
        if let Some(selection) = self.selection.filter(|_| self.dragged) {
            for (n, row) in drawn.iter_mut().enumerate() {
                if let Some((left, right)) = selection.columns(n) {
                    *row = highlight(row, left, right);
                }
            }
        }
        self.shown = window;
        drawn
    }

    /// The rule between the conversation and the composer, which says where you are.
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

    /// The conversation as it stands, for the terminal to keep.
    fn parting_rows(&mut self) -> Vec<String> {
        let (cols, _) = crossterm::terminal::size().unwrap_or((80, 24));
        self.views.truncate(1);
        self.views[0].doc.resize(cols as usize, 1);
        self.views[0].doc.parting_rows()
    }

    // --- keys ---------------------------------------------------------------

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
        // Copying clears the highlight, so the next Ctrl+C interrupts as usual.
        let highlighted = self.selection.take().filter(|_| self.dragged);
        if let Some(selection) = highlighted.filter(|_| ctrl && key.code == KeyCode::Char('c')) {
            return Outcome::Copied(self.selected(selection));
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

    /// Whether the find box or the keys of the step browser stand where the
    /// draft was.
    pub(crate) fn covers_draft(&self) -> bool {
        self.focus != Focus::Composer
    }

    /// Paste where the draft was. Only the find box takes text, and a line of
    /// it at a time, since that is all a row can match.
    pub(crate) fn paste(&mut self, text: &str) {
        if let Focus::Find(before, _) = &self.focus {
            let line = doc::clean(text.trim().lines().next().unwrap_or_default());
            self.find(format!("{before}{line}"));
        }
    }

    /// Look for `text`, staying on the match it is on while that still matches.
    fn find(&mut self, text: String) {
        self.doc().set_query(&text);
        if self.doc().matches().0 == 0 {
            self.doc().step_match(false);
        }
        if let Focus::Find(finding, _) = &mut self.focus {
            *finding = text;
        }
    }

    /// A key pressed with Ctrl or Alt while the draft is covered. Nearly all of
    /// them edit the draft or send it, and nobody can see what they would do.
    fn chord(&mut self, code: KeyCode, ctrl: bool, typing: bool) -> Outcome {
        let finding = match &self.focus {
            Focus::Find(text, _) => Some(text.clone()),
            _ => None,
        };
        match (code, finding) {
            (KeyCode::Char('c'), _) if ctrl => return Outcome::Ignored,
            (KeyCode::Char('d'), _) if ctrl && !typing => return Outcome::Ignored,
            // Reading the clipboard ends in `paste`.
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

    /// Jump between what was asked, with the keys staying where they are.
    fn question(&mut self, down: bool) {
        self.doc().go_to_question(down);
        if self.focus == Focus::Browse {
            self.doc().start_browsing(false);
        }
    }

    /// Every key and command, over the conversation until it is closed.
    pub(crate) fn show_help(&mut self) {
        if self.view().is_help {
            return;
        }
        let session = self.views[0].session.clone();
        let mut view = View::new(self.ui.clone(), Detail::All, "", Some("help".into()));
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

    /// Give the draft its place back, with the conversation left where it is.
    pub(crate) fn uncover_draft(&mut self) {
        self.selection = None;
        self.views.truncate(1);
        self.focus = Focus::Composer;
        self.doc().set_query("");
    }

    fn write_again(&mut self) {
        self.uncover_draft();
        self.doc().scroll_to_end();
    }

    /// Open what the cursor is on, or fold it back unless `only_open`.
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

    // --- mouse --------------------------------------------------------------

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
                self.selection = None;
                let down = mouse.kind == MouseEventKind::ScrollDown;
                let rows = if down { WHEEL_ROWS } else { -WHEEL_ROWS };
                self.doc().scroll_by(rows);
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.unselect();
                self.dragged = false;
                if inside {
                    self.selection = Some(Selection { from: at, to: at });
                    self.doc().hold();
                }
                let (rule, help) = self.rule_at.get();
                if at.0 == rule && at.1 >= help && !self.view().is_help {
                    self.show_help();
                } else if at.0 == rule {
                    self.doc().scroll_to_end();
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let last = self.height.saturating_sub(1);
                let Some(selection) = self.selection.as_mut() else {
                    return Outcome::Ignored;
                };
                selection.to = (at.0.min(last), at.1);
                self.dragged |= selection.to != selection.from;
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if self.selection.is_none() {
                    return Outcome::Ignored;
                }
                if !self.dragged {
                    // Opening a step scrolls to it from where the window goes
                    // once nothing holds it.
                    self.unselect();
                    self.click(at.0);
                }
            }
            _ => return Outcome::Ignored,
        }
        Outcome::Handled
    }

    pub(crate) fn copy(&mut self, text: &str) {
        self.clipboard.copy(text);
    }

    /// End the selection here, for a press somewhere else.
    pub(crate) fn unselect(&mut self) {
        self.selection = None;
        self.let_go();
    }

    /// Stop holding the window still, unless something in it is highlighted.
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

    fn selected(&self, selection: Selection) -> String {
        let rows = self.shown.iter().enumerate().filter_map(|(n, row)| {
            let (left, right) = selection.columns(n)?;
            let text = doc::plain(&row.text);
            Some(cells(&text, left, right).trim_end().to_string())
        });
        rows.collect::<Vec<_>>().join("\n")
    }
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

/// A row with the columns from `left` to `right` reversed. The row loses its
/// colors while selected, since they can start and end anywhere inside.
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
    /// Put `text` on the clipboard, the system's own or, over SSH, the one at
    /// the other end, which only the terminal can reach.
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

/// What the last copy on this thread was.
#[cfg(test)]
pub(crate) fn copied() -> Option<String> {
    COPIED.with(|copied| copied.borrow().clone())
}

#[cfg(test)]
#[path = "screen_tests.rs"]
mod tests;
