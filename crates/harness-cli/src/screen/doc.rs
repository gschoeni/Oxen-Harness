//! A conversation as a document to look through: every message taken apart
//! into items that fold, laid out into rows for a window of any size.
//!
//! The items come from the history store, which keeps every message as it was
//! stored. What the model is sent can be shorter, once older turns have been
//! summarized or old results cut. Nothing in this file touches the terminal.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use harness_store::StoredMessage;
use serde_json::Value;

use crate::markdown::{wrap_styled, MarkdownStream};
use crate::theme::Ui;
use crate::width::{fit, str_width};

/// How much of the conversation shows before anything is folded by hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) enum Detail {
    /// What you said and what the agent answered, and nothing else.
    Talk,
    /// Also one line for every thought and tool call on the way.
    #[default]
    Steps,
    /// Every thought, call, and result in full.
    All,
}

impl Detail {
    pub(crate) fn next(self) -> Self {
        match self {
            Detail::Talk => Detail::Steps,
            Detail::Steps => Detail::All,
            Detail::All => Detail::Talk,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Detail::Talk => "conversation",
            Detail::Steps => "steps",
            Detail::All => "everything",
        }
    }
}

/// Names an item for as long as its message exists, so folds and the reading
/// position survive a reload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct ItemId {
    seq: i64,
    part: u32,
}

/// The room between one part of a message and the next, where the agents a
/// call started are numbered.
const PART_STEP: u32 = 1 << 10;

/// The longest a notice can be and still show in full next to what was said. A
/// warning fits; a command's output doesn't.
const NOTICE_ROWS: usize = 3;

const QUESTION_ROWS: usize = 4;

/// Parts above every real one, so a notice sorts after the message it followed.
const NOTE_PART: u32 = 1 << 30;

/// Under a message and what it started, and above any notice that followed it.
const COMPACTED_PART: u32 = NOTE_PART - 1;

/// What stands above the first message.
const OPENING: ItemId = ItemId {
    seq: -1,
    part: NOTE_PART,
};

#[derive(Debug, Clone, PartialEq)]
enum Body {
    System(String),
    User(String),
    /// Text the harness sent the model in the user's role.
    Told(String),
    Say(String),
    Thought(String),
    Call {
        call_id: String,
        name: String,
        args: String,
        result: Option<String>,
    },
    Agent(AgentLink),
    /// Something the harness printed, like a warning or a command's output.
    Note(Vec<String>),
    /// Something the harness logged.
    Log(String),
}

/// An agent started by a `spawn_agents` call, and where its own conversation is.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AgentLink {
    pub(crate) session: String,
    pub(crate) name: String,
    pub(crate) messages: usize,
    pub(crate) state: &'static str,
}

#[derive(Debug, Clone)]
struct Item {
    id: ItemId,
    turn: usize,
    body: Body,
    /// The last thing the agent said in its turn.
    answer: bool,
}

impl Item {
    /// Whether it is part of the conversation itself.
    fn is_talk(&self) -> bool {
        matches!(self.body, Body::User(_) | Body::Say(_) | Body::Note(_))
    }

    /// What you or the model said never folds, because folding it hides the
    /// conversation itself. An agent opens into its own conversation instead.
    fn can_fold(&self) -> bool {
        !matches!(self.body, Body::User(_) | Body::Say(_) | Body::Agent(_))
    }
}

/// How an item is drawn right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Fold {
    Closed,
    Open,
    Raw,
}

/// Where the window sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scroll {
    /// At the end, moving as more arrives.
    Tail,
    /// `row` rows into an item, wherever that item ends up. Anchoring to the
    /// item keeps the reading position still while things fold above it.
    At { id: ItemId, row: usize },
    /// `row` rows below the item `after`, in the reply still being written.
    /// That reply has no item to anchor to until it is stored.
    /// It only grows at its end, which makes a count from where it starts
    /// hold the reader still while it is written.
    Live { after: Option<ItemId>, row: usize },
}

/// One row of the window.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Row {
    pub(crate) text: String,
    pub(crate) item: Option<ItemId>,
    /// The question it stands for, which has scrolled out of view above.
    pub(crate) asked: Option<ItemId>,
}

/// What has arrived below a reader who scrolled away from the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum News {
    Messages(usize),
    Steps(usize),
}

struct Block {
    id: ItemId,
    /// A blank row goes above it.
    spaced: bool,
    rows: Rc<Vec<String>>,
}

impl Block {
    fn height(&self) -> usize {
        self.rows.len() + usize::from(self.spaced)
    }
}

fn anchor_at(blocks: &[Block], top: usize) -> Scroll {
    let mut at = 0;
    for block in blocks {
        if top < at + block.height() {
            return Scroll::At {
                id: block.id,
                row: top - at,
            };
        }
        at += block.height();
    }
    Scroll::Live {
        after: blocks.last().map(|b| b.id),
        row: top - at,
    }
}

type Cached = (u64, Rc<Vec<String>>);

pub(crate) struct Doc {
    ui: Ui,
    items: Vec<Item>,
    stored: HashMap<i64, StoredMessage>,
    last_seq: i64,
    turn: usize,
    /// What was said here that no message holds, and the message it followed.
    asides: Vec<(i64, Body)>,
    /// The line that says the model has less than what is above it.
    compacted: Option<ItemId>,
    pub(crate) detail: Detail,
    folds: HashMap<ItemId, Fold>,
    /// Turns whose steps were opened while only the conversation shows.
    opened_turns: HashSet<usize>,
    scroll: Scroll,
    /// Set while the window is held still, to whether it was following the
    /// end before that and goes back to it after.
    held: Option<bool>,
    /// The newest item there was when the reader left the end.
    read_to: Option<ItemId>,
    /// The item keys act on, while browsing.
    pub(crate) cursor: Option<ItemId>,
    query: String,
    /// The items the query is found in, in order.
    found: Vec<ItemId>,
    cache: HashMap<ItemId, Cached>,
    /// Rows past the last item, which hold the reply as it is being written.
    live: Vec<String>,
    height: usize,
    width: usize,
}

impl Doc {
    pub(crate) fn new(ui: Ui, detail: Detail) -> Self {
        Self {
            ui,
            items: Vec::new(),
            stored: HashMap::new(),
            last_seq: -1,
            turn: 0,
            asides: Vec::new(),
            compacted: None,
            detail,
            folds: HashMap::new(),
            opened_turns: HashSet::new(),
            scroll: Scroll::Tail,
            held: None,
            read_to: None,
            cursor: None,
            query: String::new(),
            found: Vec::new(),
            cache: HashMap::new(),
            live: Vec::new(),
            height: 1,
            width: 80,
        }
    }

    pub(crate) fn set_ui(&mut self, ui: Ui) {
        self.ui = ui;
        self.cache.clear();
    }

    // --- content -----------------------------------------------------------

    /// Carry over the notices from a conversation this one takes over from.
    pub(crate) fn keep_notes_of(&mut self, other: &Doc) {
        for (_, body) in &other.asides {
            self.aside(body.clone());
        }
    }

    pub(crate) fn last_seq(&self) -> i64 {
        self.last_seq
    }

    /// Replace the conversation, keeping folds, notices, and the position.
    pub(crate) fn reload(&mut self, messages: Vec<StoredMessage>) {
        self.items.clear();
        self.stored.clear();
        self.cache.clear();
        self.last_seq = -1;
        self.turn = 0;
        let last = messages.last().map_or(-1, |m| m.seq);
        self.asides.retain(|(after, _)| *after <= last);
        let mut asides = std::mem::take(&mut self.asides).into_iter().peekable();
        for message in messages {
            while let Some((_, body)) = asides.next_if(|(after, _)| *after < message.seq) {
                self.aside(body);
            }
            self.append(message);
        }
        for (_, body) in asides {
            self.aside(body);
        }
    }

    pub(crate) fn append(&mut self, stored: StoredMessage) {
        let seq = stored.seq;
        let message = &stored.message;
        let text = content_text(message.get("content"));
        let mut part = 0;
        let mut add = |doc: &mut Self, body: Body| {
            doc.items.push(Item {
                id: ItemId { seq, part },
                turn: doc.turn,
                body,
                answer: false,
            });
            part += PART_STEP;
        };
        match message.get("role").and_then(Value::as_str) {
            Some("system") => add(self, Body::System(text)),
            Some("user") if stored.synthetic => add(self, Body::Told(text)),
            Some("user") => {
                self.turn += 1;
                add(self, Body::User(text));
            }
            Some("assistant") => {
                let thought = message.get("reasoning_content").and_then(Value::as_str);
                if let Some(thought) = thought.filter(|t| !t.trim().is_empty()) {
                    add(self, Body::Thought(thought.trim().to_string()));
                }
                let calls = message.get("tool_calls").and_then(Value::as_array);
                let calls = calls.map(Vec::as_slice).unwrap_or_default();
                if !text.trim().is_empty() {
                    add(self, Body::Say(text.trim().to_string()));
                    self.mark_answer();
                }
                for call in calls {
                    let field = |path: &str| {
                        let value = call.pointer(path).and_then(Value::as_str);
                        value.unwrap_or_default().to_string()
                    };
                    let body = Body::Call {
                        call_id: field("/id"),
                        name: field("/function/name"),
                        args: field("/function/arguments"),
                        result: None,
                    };
                    add(self, body);
                }
            }
            Some("tool") => {
                let id = message.get("tool_call_id").and_then(Value::as_str);
                self.set_result(id.unwrap_or_default(), &text);
            }
            _ => {}
        }
        self.last_seq = seq;
        self.stored.insert(seq, stored);
        self.find();
    }

    fn mark_answer(&mut self) {
        let turn = self.turn;
        let mut said = self.items.iter_mut().rev().take_while(|i| i.turn == turn);
        let Some(latest) = said.next() else { return };
        latest.answer = true;
        for earlier in said {
            if std::mem::take(&mut earlier.answer) {
                self.cache.remove(&earlier.id);
            }
        }
    }

    pub(crate) fn set_result(&mut self, id: &str, text: &str) {
        for item in self.items.iter_mut().rev() {
            if let Body::Call {
                call_id, result, ..
            } = &mut item.body
            {
                if call_id == id {
                    *result = Some(text.to_string());
                    self.cache.remove(&item.id);
                    return;
                }
            }
        }
    }

    /// Show something the harness has to say, after everything so far.
    pub(crate) fn note(&mut self, lines: Vec<String>) {
        self.aside(Body::Note(lines));
    }

    pub(crate) fn log(&mut self, line: &str) {
        let line = plain(line);
        if !line.trim().is_empty() {
            self.aside(Body::Log(line));
        }
    }

    fn aside(&mut self, body: Body) {
        let part = NOTE_PART + self.asides.len() as u32;
        self.items.push(Item {
            id: ItemId {
                seq: self.last_seq,
                part,
            },
            turn: self.turn,
            body: body.clone(),
            answer: false,
        });
        self.asides.push((self.last_seq, body));
    }

    /// Draw a line under message `through`, the last one the model has only a
    /// shorter version of. A later compaction covers what an earlier one did,
    /// so there is one line, which moves.
    pub(crate) fn mark_compacted(&mut self, through: i64) {
        let id = ItemId {
            seq: through,
            part: COMPACTED_PART,
        };
        let above = self.items.partition_point(|i| i.id < id);
        if self.compacted == Some(id) || above == 0 {
            return;
        }
        let line = format!(
            "  {} {}",
            self.ui.brown("⊙"),
            self.ui
                .dim("the model now has a shortened copy of everything above this line")
        );
        let item = Item {
            id,
            turn: self.items[above - 1].turn,
            body: Body::Note(vec![line]),
            answer: false,
        };
        self.items.insert(above, item);
        if let Some(before) = self.compacted.replace(id) {
            self.items.retain(|i| i.id != before);
        }
    }

    /// The prompts of every agent a call started, with the call's item.
    pub(crate) fn agent_tasks(&self) -> Vec<(ItemId, String, String)> {
        let mut out = Vec::new();
        for item in &self.items {
            let Body::Call { name, args, .. } = &item.body else {
                continue;
            };
            if name != harness_agent::FLEET_TOOL {
                continue;
            }
            let args: Value = serde_json::from_str(args).unwrap_or_default();
            let agents = args.get("agents").and_then(Value::as_array);
            for agent in agents.map(Vec::as_slice).unwrap_or_default() {
                let field = |key: &str| {
                    let value = agent.get(key).and_then(Value::as_str);
                    value.unwrap_or_default().to_string()
                };
                out.push((item.id, field("name"), field("prompt")));
            }
        }
        out
    }

    /// Put `agents` under the call that started them.
    pub(crate) fn link_agents(&mut self, call: ItemId, agents: Vec<AgentLink>) {
        let Some(at) = self.items.iter().position(|i| i.id == call) else {
            return;
        };
        let turn = self.items[at].turn;
        let end = self.items[at + 1..]
            .iter()
            .position(|i| !matches!(i.body, Body::Agent(_)))
            .map_or(self.items.len(), |n| at + 1 + n);
        let links = agents.into_iter().enumerate().map(|(n, link)| Item {
            id: ItemId {
                seq: call.seq,
                part: call.part + 1 + n as u32,
            },
            turn,
            body: Body::Agent(link),
            answer: false,
        });
        let links: Vec<Item> = links.collect();
        for link in &links {
            self.cache.remove(&link.id);
        }
        self.items.splice(at + 1..end, links);
    }

    pub(crate) fn agent_at_cursor(&self) -> Option<AgentLink> {
        match &self.item(self.cursor?)?.body {
            Body::Agent(link) => Some(link.clone()),
            _ => None,
        }
    }

    /// Something said that isn't stored yet, drawn the way it will be.
    pub(crate) fn unsaved_prompt(&self, text: &str) -> Vec<String> {
        let id = ItemId {
            seq: i64::MAX,
            part: 0,
        };
        let item = Item {
            id,
            turn: 0,
            body: Body::User(text.to_string()),
            answer: false,
        };
        self.draw(&item, Fold::Open, false)
    }

    /// What is being written right now, below the last item.
    pub(crate) fn set_live(&mut self, mut rows: Vec<String>) {
        // Sets the end of the conversation off from what is under it.
        rows.push(String::new());
        self.live = rows;
    }

    fn item(&self, id: ItemId) -> Option<&Item> {
        let at = self.items.binary_search_by_key(&id, |i| i.id).ok()?;
        self.items.get(at)
    }

    /// Whether the newest message here is still the one the store has there.
    pub(crate) fn ends_with(&self, message: &StoredMessage) -> bool {
        self.stored.get(&self.last_seq) == Some(message)
    }

    pub(crate) fn finished(&self, call: ItemId) -> bool {
        let body = self.item(call).map(|i| &i.body);
        matches!(
            body,
            Some(Body::Call {
                result: Some(_),
                ..
            })
        )
    }

    // --- what shows ---------------------------------------------------------

    fn shows(&self, item: &Item) -> bool {
        if self.detail == Detail::Talk && item.id == OPENING && self.turn > 0 {
            return false;
        }
        if self.detail != Detail::Talk || self.opened_turns.contains(&item.turn) {
            return true;
        }
        match item.body {
            Body::User(_) | Body::Note(_) => true,
            Body::Say(_) => item.answer,
            _ => false,
        }
    }

    fn fold(&self, item: &Item) -> Fold {
        self.folds.get(&item.id).copied().unwrap_or({
            let long_note = matches!(&item.body, Body::Note(lines) if lines.len() > NOTICE_ROWS);
            if long_note && self.detail == Detail::Talk {
                Fold::Closed
            } else if item.is_talk() || (self.detail == Detail::All && !is_system(item)) {
                Fold::Open
            } else {
                Fold::Closed
            }
        })
    }

    /// Whether steps of this item's turn are out of sight.
    fn hides_steps(&self, item: &Item) -> bool {
        // Nearly every hidden step comes before the answer, so look there first.
        let Ok(at) = self.items.binary_search_by_key(&item.id, |i| i.id) else {
            return false;
        };
        let same_turn = |i: &&Item| i.turn == item.turn;
        let before = self.items[..at].iter().rev().take_while(same_turn);
        let after = self.items[at..].iter().take_while(same_turn);
        item.answer
            && self.detail == Detail::Talk
            && !self.opened_turns.contains(&item.turn)
            && before.chain(after).any(|i| !self.shows(i))
    }

    fn blocks(&mut self) -> Vec<Block> {
        let mut out: Vec<Block> = Vec::new();
        let mut previous_talk = true;
        for at in 0..self.items.len() {
            let item = &self.items[at];
            if !self.shows(item) {
                continue;
            }
            let talk = item.is_talk();
            let id = item.id;
            let spaced = !out.is_empty() && (talk || previous_talk);
            previous_talk = talk;
            let rows = self.rows_of(at);
            out.push(Block { id, spaced, rows });
        }
        out
    }

    fn rows_of(&mut self, at: usize) -> Rc<Vec<String>> {
        use std::hash::{Hash, Hasher};
        let item = &self.items[at];
        let (fold, hides) = (self.fold(item), self.hides_steps(item));
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (self.width, fold, hides, &self.query).hash(&mut hasher);
        let key = hasher.finish();
        if let Some((cached, rows)) = self.cache.get(&item.id) {
            if *cached == key {
                return rows.clone();
            }
        }
        let mut rows = self.draw(item, fold, hides);
        if !self.query.is_empty() {
            for row in &mut rows {
                *row = mark_matches(&self.ui, row, &self.query);
            }
        }
        let rows = Rc::new(rows);
        self.cache.insert(item.id, (key, rows.clone()));
        rows
    }

    // --- drawing ------------------------------------------------------------

    fn draw(&self, item: &Item, fold: Fold, hides: bool) -> Vec<String> {
        let ui = &self.ui;
        let width = self.width.saturating_sub(1).max(20);
        if fold == Fold::Raw {
            return self.draw_raw(item, width);
        }
        let open = fold == Fold::Open;
        match &item.body {
            Body::User(text) => {
                let lines = wrap_plain(text, width - 4);
                let first = format!("  {} ", ui.accent("❯"));
                // Bold makes a question easy to find and a pasted page hard to read.
                let bold = lines.len() <= QUESTION_ROWS;
                prefixed(lines, &first, "    ", |l| match bold {
                    true => ui.strong(&ui.cream(l)),
                    false => ui.cream(l),
                })
            }
            Body::Say(text) => {
                let mark = if hides { ui.accent("▸") } else { " ".into() };
                let rows = markdown_rows(ui, text, width - 4);
                prefixed(rows, &format!("  {mark} "), "    ", str::to_string)
            }
            Body::Thought(text) => {
                let size = amount(text);
                if !open {
                    return vec![self.header("▸", "thought", text, &size, width)];
                }
                let mut rows = vec![self.header("▾", "thought", "", &size, width)];
                rows.extend(gutter(ui, wrap_plain(text, width - 6), "┊", |l| {
                    ui.dim(l)
                }));
                rows
            }
            Body::System(text) => self.folding("instructions", text, open, width),
            Body::Told(text) => self.folding("harness", text, open, width),
            Body::Log(line) if !open => vec![self.header("▸", "log", line, "", width)],
            Body::Log(line) => self.folding("log", line, open, width),
            Body::Note(lines) if !open => {
                let said = lines.iter().map(|l| plain(l));
                let said = said.map(|l| l.trim().to_string()).find(|l| !l.is_empty());
                let size = format!("{} lines", lines.len());
                vec![self.header("▸", "output", &said.unwrap_or_default(), &size, width)]
            }
            Body::Note(lines) => lines.iter().flat_map(|l| wrap_drawn(l, width)).collect(),
            Body::Agent(link) => {
                let state = format!("{} messages · {}", link.messages, link.state);
                let name = format!("  {}", ui.accent(&fit(&link.name, width / 2)));
                vec![format!("  {}{name}  {}", ui.dim("▸ agent"), ui.dim(&state))]
            }
            Body::Call {
                name, args, result, ..
            } => self.draw_call(name, args, result.as_deref(), open, width),
        }
    }

    fn folding(&self, label: &str, text: &str, open: bool, width: usize) -> Vec<String> {
        let size = amount(text);
        if !open {
            return vec![self.header("▸", label, text, &size, width)];
        }
        let mut rows = vec![self.header("▾", label, "", &size, width)];
        let lines = wrap_plain(text, width - 6);
        rows.extend(gutter(&self.ui, lines, "│", |l| self.ui.dim(l)));
        rows
    }

    /// `▸ label  the start of it…   size`, on one row.
    fn header(&self, mark: &str, label: &str, text: &str, size: &str, width: usize) -> String {
        let ui = &self.ui;
        let text = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        let taken = 8 + str_width(label) + str_width(size);
        let text = fit(&clean(text), width.saturating_sub(taken));
        let mut row = format!("  {} {}", ui.dim(mark), ui.brown(label));
        if !text.is_empty() {
            row.push_str(&format!("  {}", ui.dim(&text)));
        }
        if !size.is_empty() {
            row.push_str(&format!("  {}", ui.dim(size)));
        }
        row
    }

    fn draw_call(
        &self,
        name: &str,
        args: &str,
        result: Option<&str>,
        open: bool,
        width: usize,
    ) -> Vec<String> {
        let ui = &self.ui;
        if name == harness_tools::PLAN_TOOL {
            if let Some(plan) = call_picture(ui, name, args) {
                return plan.iter().flat_map(|l| wrap_drawn(l, width)).collect();
            }
        }
        let outcome = Outcome::of(result);
        let state = outcome.words();
        let target = crate::live::tool_target(args).unwrap_or_else(|| call_gist(name, args));
        let label = call_label(name);
        let room = width.saturating_sub(10 + str_width(label) + str_width(&state));
        let state = match outcome {
            Outcome::Failed(_) => ui.red(&state),
            _ => ui.dim(&state),
        };
        let mark = if open { "▾" } else { "▸" };
        let target = fit(&clean(&target.replace('\n', " ")), room);
        let mut rows = vec![format!(
            "  {} {}  {}  {state}",
            ui.dim(mark),
            ui.green(label),
            ui.cream(&target)
        )];
        if !open {
            return rows;
        }
        match call_picture(ui, name, args) {
            Some(diff) => rows.extend(diff.iter().flat_map(|l| wrap_drawn(l, width))),
            None => {
                let lines = wrap_exact(&readable_args(name, args), width - 6);
                rows.extend(gutter(ui, lines, "│", |l| ui.cream(l)));
            }
        }
        if let Some(result) = result.filter(|r| !r.trim().is_empty()) {
            rows.push(format!("    {}", ui.dim("├─")));
            let lines = wrap_exact(result.trim_end(), width - 6);
            rows.extend(gutter(ui, lines, "│", |l| ui.dim(l)));
        }
        rows
    }

    fn draw_raw(&self, item: &Item, width: usize) -> Vec<String> {
        let stored = self.stored.get(&item.id.seq);
        let json = stored.and_then(|s| serde_json::to_string_pretty(&s.message).ok());
        let title = format!("message {}", item.id.seq);
        let mut rows = vec![self.header("▾", &title, "as it was stored", "", width)];
        let lines = wrap_exact(&json.unwrap_or_default(), width - 6);
        rows.extend(gutter(&self.ui, lines, "│", |l| self.ui.code(l)));
        rows
    }

    // --- the window ---------------------------------------------------------

    /// Returns whether rows were laid out for another width.
    pub(crate) fn resize(&mut self, width: usize, height: usize) -> bool {
        self.height = height.max(1);
        std::mem::replace(&mut self.width, width.max(20)) != self.width
    }

    /// The rows in view, and how many rows are below them.
    pub(crate) fn window(&mut self) -> (Vec<Row>, usize) {
        let blocks = self.blocks();
        let (top, total) = self.top_of(&blocks);
        let mut rows = Vec::with_capacity(self.height);
        let mut at = 0;
        let wanted = top..top + self.height;
        for block in &blocks {
            let height = block.height();
            if at + height > wanted.start && at < wanted.end {
                let lead = usize::from(block.spaced);
                for n in 0..height {
                    if !wanted.contains(&(at + n)) {
                        continue;
                    }
                    let text = n.checked_sub(lead).map(|n| block.rows[n].clone());
                    rows.push(Row {
                        item: text.is_some().then_some(block.id),
                        text: text.unwrap_or_default(),
                        asked: None,
                    });
                }
            }
            at += height;
        }
        for (n, text) in self.live.iter().enumerate() {
            if wanted.contains(&(at + n)) {
                rows.push(Row {
                    text: text.clone(),
                    item: None,
                    asked: None,
                });
            }
        }
        rows.resize(self.height, Row::default());
        if let Some(cursor) = self.cursor {
            for row in rows.iter_mut().filter(|r| r.item == Some(cursor)) {
                row.text = mark_cursor(&self.ui, &row.text);
            }
        }
        if let (Some(id), Some(row)) = (self.asked_above(&blocks, top), rows.first_mut()) {
            *row = Row {
                text: self.reminder(id),
                item: None,
                asked: Some(id),
            };
        }
        (rows, total.saturating_sub(top + self.height))
    }

    fn top_of(&mut self, blocks: &[Block]) -> (usize, usize) {
        let total = blocks.iter().map(Block::height).sum::<usize>() + self.live.len();
        let furthest = total.saturating_sub(self.height);
        let top = match self.scroll {
            Scroll::Tail => return (furthest, total),
            Scroll::At { id, row } => {
                // The item may have folded away, and then its nearest earlier
                // neighbour stands in.
                let mut at = 0;
                let mut top = 0;
                for block in blocks {
                    if block.id > id {
                        break;
                    }
                    top = at
                        + if block.id == id {
                            row.min(block.height() - 1)
                        } else {
                            0
                        };
                    at += block.height();
                }
                top
            }
            Scroll::Live { after, row } => {
                let start: usize = blocks
                    .iter()
                    .take_while(|b| after.is_some_and(|after| b.id <= after))
                    .map(Block::height)
                    .sum();
                self.scroll = anchor_at(blocks, start + row);
                start + row
            }
        };
        if top >= furthest && self.held.is_none() {
            self.scroll = Scroll::Tail;
            return (furthest, total);
        }
        (top, total)
    }

    /// The question whose answer is at `top`, when it has scrolled off above.
    fn asked_above(&self, blocks: &[Block], top: usize) -> Option<ItemId> {
        let mut at = 0;
        let mut asked = None;
        for block in blocks {
            let question = self.is_question(block.id);
            if at + usize::from(block.spaced) >= top {
                // The next question is first in view, and speaks for itself.
                return asked.filter(|_| !question);
            }
            if question {
                asked = Some(block.id);
            }
            at += block.height();
        }
        asked
    }

    fn is_question(&self, id: ItemId) -> bool {
        self.item(id)
            .is_some_and(|i| matches!(i.body, Body::User(_)))
    }

    /// One row standing for a question, and which one it is.
    fn reminder(&self, id: ItemId) -> String {
        let Some(item) = self.item(id) else {
            return String::new();
        };
        let Body::User(text) = &item.body else {
            return String::new();
        };
        let place = format!("{} of {}", item.turn, self.turn);
        let room = self.width.saturating_sub(7 + str_width(&place));
        let text = fit(&clean(&text.replace('\n', " ")), room);
        let gap = " ".repeat(room.saturating_sub(str_width(&text)) + 2);
        let ui = &self.ui;
        format!(
            "  {} {}{gap}{}",
            ui.accent("❯"),
            ui.strong(&ui.cream(&text)),
            ui.dim(&place)
        )
    }

    /// Put `id` at the top of the window.
    pub(crate) fn go_to(&mut self, id: ItemId) {
        let blocks = self.blocks();
        let above = blocks.iter().take_while(|b| b.id != id);
        let top = above.map(Block::height).sum();
        self.scroll_to_row(&blocks, top);
    }

    /// Go to the question before or after the one being read. Past the last
    /// one is the end.
    pub(crate) fn go_to_question(&mut self, down: bool) {
        let blocks = self.blocks();
        let (top, _) = self.top_of(&blocks);
        let mut at = 0;
        let mut before = None;
        let mut after = None;
        for block in &blocks {
            let question = self.is_question(block.id);
            if question && at < top {
                before = Some(at);
            } else if question && at > top && after.is_none() {
                after = Some(at);
            }
            at += block.height();
        }
        match if down { after } else { before } {
            Some(row) => self.scroll_to_row(&blocks, row),
            None if down => self.scroll_to_end(),
            None => {}
        }
    }

    /// What has come in since the reader scrolled up.
    pub(crate) fn news(&self) -> Option<News> {
        let read_to = self.read_to.filter(|_| !self.following())?;
        let fresh = self.items.iter().filter(|i| i.id > read_to);
        let (said, steps) = fresh.fold((0, 0), |(said, steps), item| match item.body {
            Body::User(_) | Body::Say(_) => (said + 1, steps),
            _ => (said, steps + 1),
        });
        match (said, steps) {
            (0, 0) => None,
            (0, steps) => Some(News::Steps(steps)),
            (said, _) => Some(News::Messages(said)),
        }
    }

    /// Keep the window where it is, whatever arrives, until [`Doc::let_go`].
    pub(crate) fn hold(&mut self) {
        let blocks = self.blocks();
        let (top, _) = self.top_of(&blocks);
        if self.following() {
            self.read_to = self.items.last().map(|i| i.id);
        }
        self.held = Some(self.following());
        self.scroll = anchor_at(&blocks, top);
    }

    /// Go back to following the end if that is what [`Doc::hold`] stopped.
    /// Scrolling somewhere in the meantime lets go too, and stays there.
    pub(crate) fn let_go(&mut self) {
        if self.held.take() == Some(true) {
            self.scroll = Scroll::Tail;
        }
    }

    fn scroll_to_row(&mut self, blocks: &[Block], top: usize) {
        self.held = None;
        if self.scroll == Scroll::Tail {
            self.read_to = self.items.last().map(|i| i.id);
        }
        let total = blocks.iter().map(Block::height).sum::<usize>() + self.live.len();
        if top >= total.saturating_sub(self.height) {
            self.scroll = Scroll::Tail;
            return;
        }
        self.scroll = anchor_at(blocks, top);
    }

    pub(crate) fn scroll_by(&mut self, rows: isize) {
        let blocks = self.blocks();
        let (top, _) = self.top_of(&blocks);
        self.scroll_to_row(&blocks, top.saturating_add_signed(rows));
    }

    pub(crate) fn scroll_page(&mut self, down: bool) {
        let page = self.height.saturating_sub(2).max(1) as isize;
        self.scroll_by(if down { page } else { -page });
    }

    pub(crate) fn scroll_to_start(&mut self) {
        let blocks = self.blocks();
        self.scroll_to_row(&blocks, 0);
    }

    pub(crate) fn scroll_to_end(&mut self) {
        self.held = None;
        self.scroll = Scroll::Tail;
    }

    pub(crate) fn following(&self) -> bool {
        self.scroll == Scroll::Tail
    }

    /// Scroll only as far as it takes to have all of `id` in view, or its
    /// start when it is taller than the window.
    fn reveal(&mut self, id: ItemId) {
        let blocks = self.blocks();
        let (top, _) = self.top_of(&blocks);
        let mut at = 0;
        for block in &blocks {
            let height = block.height();
            if block.id == id {
                let end = at + height;
                if at < top || height >= self.height {
                    // Its first row would be under the question it answers.
                    let covered = !block.spaced && self.asked_above(&blocks, at).is_some();
                    self.scroll_to_row(&blocks, at.saturating_sub(usize::from(covered)));
                } else if end > top + self.height {
                    self.scroll_to_row(&blocks, end - self.height);
                }
                return;
            }
            at += height;
        }
    }

    // --- browsing -----------------------------------------------------------

    /// Put the cursor on the last item in view, or the first.
    pub(crate) fn start_browsing(&mut self, at_the_end: bool) {
        let (rows, _) = self.window();
        let mut shown = rows.iter().filter_map(|r| r.item);
        self.cursor = if at_the_end {
            shown.next_back()
        } else {
            shown.next()
        };
    }

    fn cursor_in_view(&mut self) -> bool {
        let (rows, _) = self.window();
        rows.iter()
            .any(|r| r.item.is_some() && r.item == self.cursor)
    }

    pub(crate) fn point_at(&mut self, id: ItemId) {
        self.cursor = Some(id);
    }

    fn visible_ids(&self) -> Vec<ItemId> {
        let shown = self.items.iter().filter(|i| self.shows(i));
        shown.map(|i| i.id).collect()
    }

    pub(crate) fn step(&mut self, down: bool) {
        if !self.cursor_in_view() {
            self.start_browsing(!down);
            return;
        }
        let ids = self.visible_ids();
        let Some(at) = self.cursor.and_then(|c| ids.iter().position(|i| *i == c)) else {
            return;
        };
        // An item taller than the window is read through before moving on.
        if self.reads_on(down) {
            return;
        }
        let to = if down {
            (at + 1).min(ids.len() - 1)
        } else {
            at.saturating_sub(1)
        };
        self.cursor = Some(ids[to]);
        self.reveal(ids[to]);
    }

    /// Scroll within the item under the cursor if more of it lies that way.
    fn reads_on(&mut self, down: bool) -> bool {
        let Some(cursor) = self.cursor else {
            return false;
        };
        let blocks = self.blocks();
        let (top, _) = self.top_of(&blocks);
        let mut at = 0;
        for block in &blocks {
            if block.id == cursor {
                let (start, end) = (at, at + block.height());
                let more = if down {
                    end > top + self.height
                } else {
                    start < top && block.height() > self.height
                };
                if more {
                    let half = (self.height / 2).max(1) as isize;
                    self.scroll_by(if down { half } else { -half });
                }
                return more;
            }
            at += block.height();
        }
        false
    }

    pub(crate) fn step_turn(&mut self, down: bool) {
        let asked = self
            .items
            .iter()
            .filter(|i| matches!(i.body, Body::User(_)))
            .map(|i| i.id);
        let here = self.cursor.unwrap_or(ItemId {
            seq: i64::MAX,
            part: 0,
        });
        let to = if down {
            asked.into_iter().find(|id| *id > here)
        } else {
            asked.rev().find(|id| *id < here)
        };
        if let Some(to) = to {
            self.cursor = Some(to);
            self.go_to(to);
        }
    }

    pub(crate) fn step_to_edge(&mut self, down: bool) {
        let ids = self.visible_ids();
        self.cursor = if down { ids.last() } else { ids.first() }.copied();
        if down {
            self.scroll_to_end();
        } else {
            self.scroll_to_start();
        }
    }

    pub(crate) fn set_open(&mut self, open: bool) {
        let Some(item) = self.cursor.and_then(|c| self.item(c)).cloned() else {
            return;
        };
        let fold = if open { Fold::Open } else { Fold::Closed };
        if self.hides_steps(&item) && open {
            self.opened_turns.insert(item.turn);
        } else if !open && item.answer && self.opened_turns.contains(&item.turn) {
            self.opened_turns.remove(&item.turn);
        } else if item.can_fold() && self.fold(&item) != fold {
            self.folds.insert(item.id, fold);
        } else {
            // Revealing something taller than the window goes to its first row,
            // and a click on a reply would lose the reader's place in it.
            return;
        }
        self.reveal(item.id);
    }

    pub(crate) fn toggle(&mut self) {
        let Some(item) = self.cursor.and_then(|c| self.item(c)) else {
            return;
        };
        let opened = self.detail == Detail::Talk && self.opened_turns.contains(&item.turn);
        let open = if item.answer && (opened || self.hides_steps(item)) {
            !opened
        } else {
            self.fold(item) == Fold::Closed
        };
        self.set_open(open);
    }

    /// Show the item under the cursor as the JSON it is stored as, or stop.
    pub(crate) fn toggle_raw(&mut self) {
        let Some(item) = self.cursor.and_then(|c| self.item(c)) else {
            return;
        };
        let id = item.id;
        if self.folds.get(&id) == Some(&Fold::Raw) {
            self.folds.remove(&id);
        } else if self.stored.contains_key(&id.seq) && id.part < COMPACTED_PART {
            self.folds.insert(id, Fold::Raw);
        }
        self.reveal(id);
    }

    pub(crate) fn set_detail(&mut self, detail: Detail) {
        self.detail = detail;
        self.folds.clear();
        self.opened_turns.clear();
        if let Some(cursor) = self.cursor {
            let ids = self.visible_ids();
            let near = ids.iter().rev().find(|id| **id <= cursor).or(ids.first());
            self.cursor = near.copied();
            if let Some(near) = self.cursor.filter(|_| !self.following()) {
                self.reveal(near);
            }
        }
    }

    /// The text of the item under the cursor, as it was written.
    pub(crate) fn copy_text(&self) -> Option<String> {
        let item = self.item(self.cursor?)?;
        if self.fold(item) == Fold::Raw {
            let stored = self.stored.get(&item.id.seq)?;
            return serde_json::to_string_pretty(&stored.message).ok();
        }
        Some(item_text(item))
    }

    // --- searching ----------------------------------------------------------

    pub(crate) fn query(&self) -> &str {
        &self.query
    }

    pub(crate) fn set_query(&mut self, query: &str) {
        self.query = query.to_lowercase();
        self.find();
    }

    fn find(&mut self) {
        self.found.clear();
        if self.query.is_empty() {
            return;
        }
        let has = |i: &&Item| item_text(i).to_lowercase().contains(&self.query);
        self.found = self.items.iter().filter(has).map(|i| i.id).collect();
    }

    /// Where the cursor is among the matches, counting from 1, and how many
    /// there are.
    pub(crate) fn matches(&self) -> (usize, usize) {
        let at = self.found.iter().position(|id| Some(*id) == self.cursor);
        (at.map_or(0, |n| n + 1), self.found.len())
    }

    /// Go to the next match, opening whatever it is folded inside of.
    pub(crate) fn step_match(&mut self, down: bool) {
        let found = &self.found;
        let here = self.cursor.unwrap_or(ItemId { seq: -1, part: 0 });
        let next = if down {
            found.iter().find(|id| **id > here).or(found.first())
        } else {
            found.iter().rev().find(|id| **id < here).or(found.last())
        };
        let Some(id) = next.copied() else { return };
        self.cursor = Some(id);
        let Some(item) = self.item(id) else { return };
        let turn = item.turn;
        if !self.shows(item) {
            self.opened_turns.insert(turn);
        }
        if self.item(id).is_some_and(|i| self.fold(i) == Fold::Closed) {
            self.folds.insert(id, Fold::Open);
        }
        self.reveal_match(id);
    }

    fn reveal_match(&mut self, id: ItemId) {
        let blocks = self.blocks();
        let mut at = 0;
        for block in &blocks {
            if block.id == id {
                let lead = usize::from(block.spaced);
                let hit = |row: &String| plain(row).to_lowercase().contains(&self.query);
                let row = block.rows.iter().position(hit).unwrap_or(0) + lead;
                let third = self.height / 3;
                self.scroll_to_row(&blocks, (at + row).saturating_sub(third));
                return;
            }
            at += block.height();
        }
    }

    pub(crate) fn all_rows(&mut self) -> Vec<String> {
        rows_in(self.blocks())
    }

    /// Every row but the opening ones, for leaving behind in the terminal on
    /// the way out, where the opening was printed on the way in.
    pub(crate) fn parting_rows(&mut self) -> Vec<String> {
        let mut blocks = self.blocks();
        blocks.retain(|b| b.id != OPENING);
        rows_in(blocks)
    }
}

fn rows_in(blocks: Vec<Block>) -> Vec<String> {
    let mut out = Vec::new();
    for block in blocks {
        if block.spaced {
            out.push(String::new());
        }
        out.extend(block.rows.iter().cloned());
    }
    out
}

fn is_system(item: &Item) -> bool {
    matches!(item.body, Body::System(_))
}

enum Outcome {
    Running,
    /// The call returned and left a command running.
    Background,
    Ok(usize),
    Failed(String),
}

impl Outcome {
    fn of(result: Option<&str>) -> Self {
        let Some(result) = result else {
            return Outcome::Running;
        };
        if result.starts_with("tool error") {
            return Outcome::Failed("failed".into());
        }
        match result
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("exit_code: "))
        {
            Some("0") | None => Outcome::Ok(result.trim_end().lines().count()),
            Some("still-running") => Outcome::Background,
            Some(code) => Outcome::Failed(format!("exit {code}")),
        }
    }

    fn words(&self) -> String {
        match self {
            Outcome::Running => "running".into(),
            Outcome::Background => "left running".into(),
            Outcome::Ok(1) => "1 line".into(),
            Outcome::Ok(n) => format!("{n} lines"),
            Outcome::Failed(how) => how.clone(),
        }
    }
}

fn call_label(name: &str) -> &str {
    match name {
        "run_shell" => "shell",
        "read_file" => "read",
        "write_file" => "write",
        "edit_file" => "edit",
        "search_files" => "search",
        "find_files" => "find",
        "web_search" => "web",
        "web_fetch" => "fetch",
        "spawn_agents" => "agents",
        "ask_user_question" => "question",
        other => other,
    }
}

/// The drawings tools already have for their arguments, like a diff or a checklist.
fn call_picture(ui: &Ui, name: &str, args: &str) -> Option<Vec<String>> {
    let mut parsed: Value = serde_json::from_str(args).ok()?;
    clean_strings(&mut parsed);
    let args = parsed.to_string();
    if name == harness_tools::PLAN_TOOL {
        return crate::plan::render_plan_block(ui, &args);
    }
    crate::diff::render_file_change(ui, name, &args)
}

fn clean_strings(value: &mut Value) {
    match value {
        Value::String(text) => *text = clean_lines(text),
        Value::Array(items) => items.iter_mut().for_each(clean_strings),
        Value::Object(fields) => fields.values_mut().for_each(clean_strings),
        _ => {}
    }
}

/// What a call is about, when no single argument says it.
fn call_gist(name: &str, args: &str) -> String {
    let parsed: Value = serde_json::from_str(args).unwrap_or_default();
    if name == harness_agent::FLEET_TOOL {
        let agents = parsed.get("agents").and_then(Value::as_array);
        let names = agents.map(Vec::as_slice).unwrap_or_default().iter();
        let names = names.filter_map(|a| a.get("name")?.as_str());
        return names.collect::<Vec<_>>().join(", ");
    }
    if name == harness_tools::ASK_USER_TOOL {
        let question = parsed.pointer("/questions/0/question");
        return question.and_then(Value::as_str).unwrap_or_default().into();
    }
    let first = parsed
        .as_object()
        .and_then(|o| o.values().find_map(Value::as_str));
    first.unwrap_or_default().to_string()
}

/// A call's arguments the way a person would write them.
fn readable_args(name: &str, args: &str) -> String {
    let Ok(parsed) = serde_json::from_str::<Value>(args) else {
        return args.to_string();
    };
    if name == harness_tools::RUN_SHELL_TOOL {
        if let Some(command) = parsed.get("command").and_then(Value::as_str) {
            return command.to_string();
        }
    }
    let Some(fields) = parsed.as_object() else {
        return parsed.to_string();
    };
    let field = |(key, value): (&String, &Value)| match value {
        Value::String(text) if text.contains('\n') => format!("{key}:\n{text}"),
        Value::String(text) => format!("{key}: {text}"),
        other => format!(
            "{key}: {}",
            serde_json::to_string_pretty(other).unwrap_or_default()
        ),
    };
    fields.iter().map(field).collect::<Vec<_>>().join("\n")
}

fn item_text(item: &Item) -> String {
    match &item.body {
        Body::System(t)
        | Body::User(t)
        | Body::Told(t)
        | Body::Say(t)
        | Body::Thought(t)
        | Body::Log(t) => t.clone(),
        Body::Call {
            name, args, result, ..
        } => {
            let result = result.as_deref().unwrap_or_default();
            format!("{}\n{result}", readable_args(name, args))
        }
        Body::Agent(link) => link.name.clone(),
        Body::Note(lines) => lines
            .iter()
            .map(|l| plain(l))
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

fn content_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => {
            let part = |p: &Value| match p.get("type").and_then(Value::as_str) {
                Some("text") => p.get("text").and_then(Value::as_str).map(str::to_string),
                Some("image_url") => Some(image_text(p)),
                Some(other) => Some(format!("[{other}]")),
                None => None,
            };
            parts.iter().filter_map(part).collect::<Vec<_>>().join("\n")
        }
        _ => String::new(),
    }
}

/// Where an image is, for opening it, since this screen doesn't draw them.
fn image_text(part: &Value) -> String {
    let at = part.pointer("/image_url/url").and_then(Value::as_str);
    match at.filter(|at| !at.starts_with("data:")) {
        Some(at) => format!("[image: {at}]"),
        None => "[image]".into(),
    }
}

fn amount(text: &str) -> String {
    match text.chars().count() {
        n if n < 1_000 => format!("{n} chars"),
        n if n < 10_000 => format!("{:.1}k chars", n as f64 / 1_000.0),
        n => format!("{}k chars", n / 1_000),
    }
}

/// Tabs to spaces and control characters out, since a stray one in a tool's
/// output would move the cursor under the rest of the frame.
pub(super) fn clean(line: &str) -> String {
    let line = line.replace('\t', "    ");
    line.chars().filter(|c| !c.is_control()).collect()
}

/// [`clean`] for text that keeps its line breaks.
pub(super) fn clean_lines(text: &str) -> String {
    text.split('\n').map(clean).collect::<Vec<_>>().join("\n")
}

/// Break prose between words, keeping each line's own indentation.
pub(super) fn wrap_plain(text: &str, width: usize) -> Vec<String> {
    let width = width.max(10);
    let wrap = |line: &str| {
        let line = clean(line);
        if str_width(&line) <= width {
            return vec![line];
        }
        let words = line.trim_start();
        let indent = " ".repeat((line.len() - words.len()).min(width / 2));
        let rows = wrap_styled(words, width - indent.len());
        rows.into_iter().map(|r| format!("{indent}{r}")).collect()
    };
    at_least_one(text.lines().flat_map(wrap).collect())
}

/// Break code and output wherever the window ends, so every space in it is
/// where it was.
pub(super) fn wrap_exact(text: &str, width: usize) -> Vec<String> {
    let width = width.max(10);
    let mut rows = Vec::new();
    for line in text.lines() {
        let (mut row, mut used) = (String::new(), 0);
        for c in clean(line).chars() {
            let wide = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
            if used + wide > width {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
            row.push(c);
            used += wide;
        }
        rows.push(row);
    }
    at_least_one(rows)
}

/// Break a line that carries its own colors, only if it has to be.
pub(super) fn wrap_drawn(line: &str, width: usize) -> Vec<String> {
    if str_width(&plain(line)) <= width {
        return vec![line.to_string()];
    }
    wrap_styled(line, width)
}

fn at_least_one(rows: Vec<String>) -> Vec<String> {
    if rows.is_empty() {
        vec![String::new()]
    } else {
        rows
    }
}

pub(super) fn gutter(
    ui: &Ui,
    lines: Vec<String>,
    rule: &str,
    style: impl Fn(&str) -> String,
) -> Vec<String> {
    let rule = ui.dim(rule);
    let row = |l: &String| format!("    {rule} {}", style(l));
    lines.iter().map(row).collect()
}

fn prefixed(
    lines: Vec<String>,
    first: &str,
    rest: &str,
    style: impl Fn(&str) -> String,
) -> Vec<String> {
    let row = |(n, l): (usize, &String)| {
        let lead = if n == 0 { first } else { rest };
        format!("{lead}{}", style(l))
    };
    lines.iter().enumerate().map(row).collect()
}

pub(crate) fn markdown_rows(ui: &Ui, text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    {
        let mut md = MarkdownStream::new(ui.clone(), &mut out).with_width(width);
        md.push(&clean_lines(text));
        md.finish();
    }
    let text = String::from_utf8_lossy(&out).into_owned();
    let mut rows: Vec<String> = text
        .trim_end_matches('\n')
        .split('\n')
        .flat_map(|l| wrap_drawn(l, width))
        .collect();
    // Rows that only carry styling would read as stray blank lines.
    while rows.first().is_some_and(|r| plain(r).trim().is_empty()) && rows.len() > 1 {
        rows.remove(0);
    }
    rows
}

pub(crate) fn plain(styled: &str) -> String {
    let mut out = String::with_capacity(styled.len());
    let mut chars = styled.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\x07' {
                        break;
                    }
                    if c == '\x1b' {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Every row starts with a column kept free for this.
fn mark_cursor(ui: &Ui, row: &str) -> String {
    match row.strip_prefix(' ') {
        Some(rest) => format!("{}{rest}", ui.accent("▌")),
        None => row.to_string(),
    }
}

/// A row that contains the query is redrawn plainly with each match reversed,
/// since a match can start and end inside differently styled text.
fn mark_matches(ui: &Ui, row: &str, query: &str) -> String {
    let text = plain(row);
    let lower = text.to_lowercase();
    // Lowercasing can change a string's length, and then positions don't map.
    if lower.len() != text.len() || !lower.contains(query) {
        return row.to_string();
    }
    let mut out = String::new();
    let mut from = 0;
    while let Some(at) = lower[from..].find(query) {
        let (start, end) = (from + at, from + at + query.len());
        if !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            return row.to_string();
        }
        out.push_str(&ui.cream(&text[from..start]));
        out.push_str(&format!("\x1b[7m{}\x1b[27m", &text[start..end]));
        from = end;
    }
    out.push_str(&ui.cream(&text[from..]));
    out
}

#[cfg(test)]
#[path = "doc_tests.rs"]
mod tests;
