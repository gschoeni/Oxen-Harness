//! The reply as it is written, before it is stored.

use std::cell::RefCell;
use std::io::{self, Write};
use std::rc::Rc;

use crate::markdown::MarkdownStream;
use crate::theme::Ui;

use super::doc::{clean_lines, gutter, markdown_rows, wrap_drawn_exact, wrap_exact, wrap_plain};

#[derive(Default)]
pub(crate) struct Writing {
    /// What the user just said, until it is stored.
    pub(crate) asked: Option<String>,
    thinking: String,
    reply: Option<Reply>,
}

impl Writing {
    /// The message is drawn from the store now, and would show twice if it
    /// stayed here.
    pub(crate) fn stored(&mut self) {
        *self = Self::default();
    }

    /// The reply was cut off, and the model is about to write it again.
    pub(crate) fn start_over(&mut self) {
        self.thinking.clear();
        self.reply = None;
    }

    pub(crate) fn think(&mut self, text: &str) {
        self.thinking.push_str(text);
    }

    /// Returns whether this is the start of the reply.
    pub(crate) fn say(&mut self, ui: &Ui, text: &str) -> bool {
        let starts = self.reply.is_none();
        let reply = self.reply.get_or_insert_with(|| Reply::new(ui, 80));
        reply.push(text);
        starts
    }

    /// A reply cut off before it was stored would be lost with the turn.
    pub(crate) fn take_unstored(&mut self) -> Option<String> {
        let reply = std::mem::take(self).reply?.raw;
        (!reply.trim().is_empty()).then_some(reply)
    }

    /// `thought` is how many rows of thinking to show, newest last.
    pub(super) fn rows(&mut self, ui: &Ui, cols: usize, thought: usize) -> Vec<String> {
        let mut rows = Vec::new();
        if thought > 0 && !self.thinking.trim().is_empty() {
            let width = cols.saturating_sub(7).max(10);
            let text = self.thinking.trim();
            // Only the end shows, which makes only the end worth wrapping.
            let from = text.len().saturating_sub(thought.saturating_mul(width * 4));
            let from = (from..text.len()).find(|n| text.is_char_boundary(*n));
            let mut lines = wrap_plain(&text[from.unwrap_or(0)..], width);
            let hidden = lines.len().saturating_sub(thought);
            lines.drain(..hidden);
            rows.push(String::new());
            rows.push(format!("  {} {}", ui.dim("▾"), ui.brown("thinking")));
            rows.extend(gutter(ui, lines, "┊", |l| ui.dim(l)));
        }
        if let Some(reply) = self.reply.as_mut() {
            rows.push(String::new());
            let reply = reply.rows(ui, cols.saturating_sub(5).max(10));
            rows.extend(reply.into_iter().map(|r| format!("    {r}")));
        }
        rows
    }
}

#[derive(Clone, Default)]
struct Shared(Rc<RefCell<Vec<u8>>>);

impl Write for Shared {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Markdown that keeps arriving. Finished lines are laid out once; only the
/// unfinished one is redone for each frame, however long the reply gets.
struct Reply {
    raw: String,
    width: usize,
    markdown: MarkdownStream<Shared>,
    out: Shared,
    rows: Vec<String>,
    in_code: bool,
}

impl Reply {
    fn new(ui: &Ui, width: usize) -> Self {
        let out = Shared::default();
        Self {
            raw: String::new(),
            width,
            markdown: MarkdownStream::new(ui.for_screen(), out.clone()).with_width(width),
            out,
            rows: Vec::new(),
            in_code: false,
        }
    }

    fn push(&mut self, text: &str) {
        let text = clean_lines(text);
        for piece in text.split_inclusive('\n') {
            self.raw.push_str(piece);
            if piece.ends_with('\n') && self.last_line().starts_with("```") {
                self.in_code = !self.in_code;
            }
        }
        self.markdown.push(&text);
    }

    fn last_line(&self) -> &str {
        let text = self.raw.strip_suffix('\n').unwrap_or(&self.raw);
        text.rsplit('\n').next().unwrap_or_default().trim_start()
    }

    fn rows(&mut self, ui: &Ui, width: usize) -> Vec<String> {
        if width != self.width {
            let raw = std::mem::take(&mut self.raw);
            *self = Self::new(ui, width);
            self.push(&raw);
        }
        let mut out = self.out.0.borrow_mut();
        if let Some(end) = out.iter().rposition(|b| *b == b'\n') {
            let done: Vec<u8> = out.drain(..=end).collect();
            let done = String::from_utf8_lossy(&done);
            let lines = done.trim_end_matches('\n').split('\n');
            self.rows
                .extend(lines.flat_map(|l| wrap_drawn_exact(l, width)));
        }
        drop(out);
        let mut rows = self.rows.clone();
        let unfinished = self.raw.rsplit('\n').next().unwrap_or_default();
        if self.in_code {
            let lines = wrap_exact(unfinished, width);
            rows.extend(lines.iter().map(|l| ui.code(l)));
        } else if unfinished.starts_with(['|', '`']) {
            // A table or a fence looks like nothing until it is complete.
            let lines = wrap_exact(unfinished, width);
            rows.extend(lines.iter().map(|l| ui.dim(l)));
        } else if !unfinished.trim().is_empty() {
            rows.extend(markdown_rows(ui, unfinished, width));
        }
        rows
    }
}
