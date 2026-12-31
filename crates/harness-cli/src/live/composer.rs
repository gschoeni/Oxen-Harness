//! The composer's edit buffer and recallable input history — the pure,
//! terminal-free core of the live input box, so the editing rules can be
//! unit-tested in isolation.
//!
//! It also owns the **paste registry**: a bulky paste (a stack trace, a whole
//! file) is staged here and shown as a one-line `[Paste #1, +240 lines]` chip
//! instead of burying the composer, then expanded back to the real text at
//! submit ([`stage_paste`] / [`expand_pastes`]). Same shape as the media chips
//! in [`crate::media`], but the text never leaves the process — there is no
//! file to attach, so it round-trips through this registry instead.

use std::collections::HashMap;
use std::sync::Mutex;

use crossterm::event::{KeyCode, KeyModifiers};

use super::keys::{apply_buf, edit_op, BufOp};
use super::text::{render_text_line, wrap_line};
use crate::width::char_width;

/// A paste bulky enough to collapse into a chip: more lines than this…
const PASTE_MAX_LINES: usize = 10;
/// …or more characters than this.
const PASTE_MAX_CHARS: usize = 1000;

/// Bulky pastes staged this session, newest last, looked up by chip label.
static PASTES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Whether a paste is too big to sit in the composer as raw text.
pub(super) fn is_bulky(text: &str) -> bool {
    text.chars().count() > PASTE_MAX_CHARS || text.lines().count() > PASTE_MAX_LINES
}

/// Stage `text` behind a fresh chip label and return the label — either
/// `[Paste #1, +240 lines]` for a multi-line paste or `[Paste #1, 4021 chars]`
/// for one long line. The size rides in the label so the chip says *what* was
/// pasted without the user having to expand it.
pub(super) fn stage_paste(text: &str) -> String {
    let mut staged = PASTES.lock().expect("paste registry poisoned");
    let n = staged.len() + 1;
    let lines = text.lines().count();
    let label = if lines > 1 {
        format!("[Paste #{n}, +{lines} lines]")
    } else {
        format!("[Paste #{n}, {} chars]", text.chars().count())
    };
    staged.push((label.clone(), text.to_string()));
    label
}

fn staged(label: &str) -> Result<Option<String>, String> {
    let staged = PASTES.lock().map_err(|e| e.to_string())?;
    let found = staged.iter().find(|(staged, _)| staged == label);
    Ok(found.map(|(_, body)| body.clone()))
}

/// Expand every staged paste chip in `text` back to the text it stands for.
/// Chips that were never handed out (the user typed those words) are left
/// alone, and expansion is idempotent for text holding none.
pub(super) fn expand_pastes(text: &str) -> String {
    let staged = PASTES.lock().expect("paste registry poisoned");
    let mut out = text.to_string();
    for (label, body) in staged.iter() {
        if out.contains(label.as_str()) {
            out = out.replace(label.as_str(), body);
        }
    }
    out
}

/// The `[start, end)` char span of the chip token covering position `at`, if
/// `at` lies inside one. A chip is `[Image #N]`, `[PDF #N]`, `[Video #N]`,
/// or `[Paste #N, …]`.
fn chip_span(buf: &[char], at: usize) -> Option<(usize, usize)> {
    let start = buf[..=at.min(buf.len().saturating_sub(1))]
        .iter()
        .rposition(|c| *c == '[')?;
    let end = buf[start..].iter().position(|c| *c == ']')? + start + 1;
    if at >= end {
        return None;
    }
    let token: String = buf[start..end].iter().collect();
    let inner = &token[1..token.len() - 1];
    let (word, rest) = inner.split_once(" #")?;
    if !matches!(word, "Image" | "PDF" | "Video" | "Paste") {
        return None;
    }
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let tail = &rest[digits..];
    (tail.is_empty() || (word == "Paste" && tail.starts_with(", "))).then_some((start, end))
}

/// Plain single-line fields share the composer's editing keys, but never
/// interpret pasted text as media or stash it in chat history.
pub(crate) struct LineInput(Composer);

impl LineInput {
    pub(crate) fn new(value: &str) -> Self {
        Self(Composer::seeded(value))
    }

    pub(crate) fn text(&self) -> String {
        self.0.text()
    }

    pub(crate) fn paste(&mut self, text: &str) {
        let c = &mut self.0;
        let at = c.cursor;
        let old_len = c.buf.len();
        c.buf
            .splice(at..at, text.chars().filter(|ch| !ch.is_control()));
        c.cursor += c.buf.len() - old_len;
    }

    pub(crate) fn edit(&mut self, code: KeyCode, mods: KeyModifiers) {
        let c = &mut self.0;
        match edit_op(code, mods) {
            Some(BufOp::KillToStart) => c.set_text(""),
            Some(BufOp::Backspace) if c.cursor > 0 => {
                c.cursor -= 1;
                c.buf.remove(c.cursor);
            }
            Some(BufOp::Delete) if c.cursor < c.buf.len() => {
                c.buf.remove(c.cursor);
            }
            Some(op) => apply_buf(c, op),
            None => {}
        }
    }

    pub(crate) fn render(&self, width: usize, mask: bool) -> String {
        if width == 0 {
            return String::new();
        }
        let c = &self.0;
        // The renderer adds a blank caret cell after the final character.
        let room = width - usize::from(c.cursor == c.buf.len());
        if mask {
            // Build only the visible bullets, even for a large paste.
            let masked = vec!['•'; c.buf.len().min(room)];
            let cursor = c.cursor.min(width - 1);
            return render_text_line(&masked, Some(cursor), 0..0, room).0;
        }
        render_text_line(c.chars(), Some(c.cursor), 0..0, room).0
    }
}

/// The composer's edit buffer: text (which may contain `\n` for multi-line
/// input) and a caret position. Pure and terminal-free so the editing rules can
/// be unit-tested in isolation. The caret is a character index in `0..=buf.len()`.
///
/// Single-line behavior is unchanged when the buffer holds no `\n`: `move_home`
/// / `move_end` and the line helpers all collapse to the whole buffer.
pub(super) struct Composer {
    buf: Vec<char>,
    cursor: usize,
}

impl Composer {
    pub(super) fn new() -> Self {
        Self {
            buf: Vec::new(),
            cursor: 0,
        }
    }

    /// A buffer pre-loaded with `text`, caret at the end — used to seed inline
    /// editing of a queued message and history recall.
    pub(super) fn seeded(text: &str) -> Self {
        let buf: Vec<char> = text.chars().collect();
        let cursor = buf.len();
        Self { buf, cursor }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// The buffer's contents as a string (newlines included).
    pub(super) fn text(&self) -> String {
        self.buf.iter().collect()
    }

    pub(super) fn chars(&self) -> &[char] {
        &self.buf
    }

    pub(super) fn cursor(&self) -> usize {
        self.cursor
    }

    /// The buffer split into its visual lines (on `\n`).
    pub(super) fn lines(&self) -> Vec<String> {
        self.text().split('\n').map(str::to_string).collect()
    }

    /// The caret's `(line, column)`, both 0-based.
    pub(super) fn line_col(&self) -> (usize, usize) {
        let mut line = 0;
        let mut col = 0;
        for &c in &self.buf[..self.cursor] {
            if c == '\n' {
                line += 1;
                col = 0;
            } else {
                col += 1;
            }
        }
        (line, col)
    }

    /// Buffer index where each line begins.
    fn line_starts(&self) -> Vec<usize> {
        let mut starts = vec![0];
        for (i, &c) in self.buf.iter().enumerate() {
            if c == '\n' {
                starts.push(i + 1);
            }
        }
        starts
    }

    /// Length (in chars) of line `n`, excluding its trailing newline.
    fn line_len(&self, n: usize) -> usize {
        let starts = self.line_starts();
        let start = starts[n];
        let end = starts.get(n + 1).map(|s| s - 1).unwrap_or(self.buf.len());
        end - start
    }

    /// Insert `c` at the caret and advance past it.
    pub(super) fn insert_char(&mut self, c: char) {
        self.buf.insert(self.cursor, c);
        self.cursor += 1;
    }

    /// Insert a hard line break at the caret (multi-line input).
    pub(super) fn insert_newline(&mut self) {
        self.insert_char('\n');
    }

    /// Delete the character before the caret (Backspace). A chip
    /// (`[Image #2]`, `[Paste #1, +40 lines]`) is one token: deleting into it
    /// removes the whole chip rather than leaving a corrupted label that no
    /// longer resolves to its file.
    pub(super) fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        if let Some((start, end)) = chip_span(&self.buf, self.cursor - 1) {
            self.buf.drain(start..end);
            self.cursor = start;
            return;
        }
        self.cursor -= 1;
        self.buf.remove(self.cursor);
    }

    /// Delete the character at the caret (Delete / forward-delete); a chip
    /// under the caret goes as a whole.
    pub(super) fn delete(&mut self) {
        if self.cursor >= self.buf.len() {
            return;
        }
        if let Some((start, end)) = chip_span(&self.buf, self.cursor) {
            self.buf.drain(start..end);
            self.cursor = start;
            return;
        }
        self.buf.remove(self.cursor);
    }

    pub(super) fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub(super) fn move_right(&mut self) {
        if self.cursor < self.buf.len() {
            self.cursor += 1;
        }
    }

    /// Move the caret to the start of the previous word (readline `M-b`):
    /// skip separators leftward, then the word itself.
    pub(super) fn move_word_left(&mut self) {
        while self.cursor > 0 && !is_word_char(self.buf[self.cursor - 1]) {
            self.cursor -= 1;
        }
        while self.cursor > 0 && is_word_char(self.buf[self.cursor - 1]) {
            self.cursor -= 1;
        }
    }

    /// Move the caret past the end of the next word (readline `M-f`):
    /// skip separators rightward, then the word itself.
    pub(super) fn move_word_right(&mut self) {
        let n = self.buf.len();
        while self.cursor < n && !is_word_char(self.buf[self.cursor]) {
            self.cursor += 1;
        }
        while self.cursor < n && is_word_char(self.buf[self.cursor]) {
            self.cursor += 1;
        }
    }

    /// Delete from the start of the previous word to the caret
    /// (Alt+Backspace / Ctrl+W).
    pub(super) fn delete_word_back(&mut self) {
        let end = self.cursor;
        self.move_word_left();
        self.buf.drain(self.cursor..end);
    }

    /// Delete from the caret through the end of the next word (Alt+D).
    pub(super) fn delete_word_forward(&mut self) {
        let start = self.cursor;
        self.move_word_right();
        self.buf.drain(start..self.cursor);
        self.cursor = start;
    }

    /// Delete from the caret to the end of the line (readline `C-k`); at the
    /// end of a line, join it with the next (delete the newline).
    pub(super) fn kill_to_end(&mut self) {
        let (line, _) = self.line_col();
        let end = self.line_starts()[line] + self.line_len(line);
        if self.cursor == end {
            if end < self.buf.len() {
                self.buf.remove(end);
            }
        } else {
            self.buf.drain(self.cursor..end);
        }
    }

    /// Delete from the start of the line to the caret (readline `C-u`).
    pub(super) fn kill_to_start(&mut self) {
        let (line, _) = self.line_col();
        let start = self.line_starts()[line];
        self.buf.drain(start..self.cursor);
        self.cursor = start;
    }

    /// Move to the start of the current line.
    pub(super) fn move_home(&mut self) {
        let (line, _) = self.line_col();
        self.cursor = self.line_starts()[line];
    }

    /// Move to the end of the current line.
    pub(super) fn move_end(&mut self) {
        let (line, _) = self.line_col();
        self.cursor = self.line_starts()[line] + self.line_len(line);
    }

    /// Moves the caret one row up or down in the draft as it wraps at `width`,
    /// keeping the column where the row allows. False when there is no row that
    /// way, which is where the arrows walk the prompt history.
    pub(super) fn move_row(&mut self, up: bool, width: usize) -> bool {
        let mut rows = Vec::new();
        for (line, at) in self.lines().iter().zip(self.line_starts()) {
            let line: Vec<char> = line.chars().collect();
            for (start, row) in wrap_line(&line, width) {
                let end = at + start + row.len();
                // Where a line wraps, the spot just past a row's last char is
                // the next row's first, so the caret stops one short of it.
                let wraps = end < at + line.len();
                rows.push((at + start, end - usize::from(wraps)));
            }
        }
        let row = rows.partition_point(|&(start, _)| start <= self.cursor) - 1;
        let target = if up {
            row.checked_sub(1)
        } else {
            Some(row + 1)
        };
        let Some(&(start, last)) = target.and_then(|t| rows.get(t)) else {
            return false;
        };
        // Columns are cells, not chars: a CJK glyph spans two.
        let cells = |range: &[char]| range.iter().map(|&c| char_width(c)).sum::<usize>();
        let column = cells(&self.buf[rows[row].0..self.cursor]);
        let fits = (start..=last).take_while(|&at| cells(&self.buf[start..at]) <= column);
        self.cursor = fits.last().unwrap_or(start);
        true
    }

    /// Returns whether there was one to open. A failure leaves the draft alone.
    pub(super) fn open_paste_at(&mut self, at: usize) -> Result<bool, String> {
        if at >= self.buf.len() {
            return Ok(false);
        }
        let Some((start, end)) = chip_span(&self.buf, at) else {
            return Ok(false);
        };
        let label: String = self.buf[start..end].iter().collect();
        let Some(body) = staged(&label)? else {
            return Ok(false);
        };
        let body: Vec<char> = body.chars().collect();
        self.cursor = start + body.len();
        self.buf.splice(start..end, body);
        Ok(true)
    }

    /// Replace the whole buffer (history recall), caret at the end.
    pub(super) fn set_text(&mut self, text: &str) {
        self.buf = text.chars().collect();
        self.cursor = self.buf.len();
    }

    /// Take the buffer's contents, clearing it and resetting the caret.
    pub(super) fn take(&mut self) -> String {
        let line: String = self.buf.drain(..).collect();
        self.cursor = 0;
        line
    }
}

/// What counts as a word for word-wise movement and deletion: alphanumerics
/// (readline's default). Punctuation like `-`, `/`, and `.` separates, so
/// hopping through paths and model ids stops at each segment.
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric()
}

/// Recallable input history: past submissions plus the in-progress draft at
/// `pos == entries.len()`. Whatever the box held is kept when Up or Down leaves
/// it, so walking into the past and back never loses typing, whether that was
/// the draft or an edit to an old prompt.
#[derive(Default)]
pub(super) struct History {
    entries: Vec<String>,
    pos: usize,
    /// What the box held at each place the arrows left, until the next send
    /// or switch to another box.
    held: HashMap<usize, String>,
    /// Walks left part way by switching to another box, by box.
    left: HashMap<String, Walk>,
}

/// A place in the history, set aside while another box is in use.
struct Walk {
    pos: usize,
    held: HashMap<usize, String>,
    /// What the box showed, which may be an edit no entry holds.
    shown: String,
    /// Where the draft sat in `held`. Entries sent since then move it.
    newest: usize,
    /// The text kept as the box's draft. If that has since been sent or
    /// replaced, the walk is out of date.
    kept: String,
}

impl History {
    /// Seed history with prior entries (newest last), recall positioned at the
    /// live draft. Used to carry `prompt_history.txt` into the session.
    pub(super) fn with_entries(entries: Vec<String>) -> Self {
        let pos = entries.len();
        Self {
            entries,
            pos,
            held: HashMap::new(),
            left: HashMap::new(),
        }
    }

    /// The entries, newest last (for persisting back to disk).
    pub(super) fn entries(&self) -> &[String] {
        &self.entries
    }

    /// Record a submitted line (de-duped against the most recent) and reset the
    /// recall position back to the live draft.
    pub(super) fn push(&mut self, line: &str) {
        if !line.is_empty() && self.entries.last().map(String::as_str) != Some(line) {
            self.entries.push(line.to_string());
        }
        self.pos = self.entries.len();
        self.held.clear();
    }

    /// The text to show one entry back, or `None` at the oldest.
    pub(super) fn prev(&mut self, current: &str) -> Option<String> {
        if self.pos == 0 {
            return None;
        }
        self.leave(current);
        self.pos -= 1;
        Some(self.shown())
    }

    /// The text to show one entry forward, the draft past the newest, or
    /// `None` at the draft.
    pub(super) fn next(&mut self, current: &str) -> Option<String> {
        if self.pos >= self.entries.len() {
            return None;
        }
        self.leave(current);
        self.pos += 1;
        Some(self.shown())
    }

    /// Every box shares this history, so a switch that kept the place in it
    /// would let Down put this box's draft in the next one. Returns the text to
    /// keep for the box being left, which is its draft if it has one. A walk
    /// that edited an old prompt waits for [`History::resume_walk`].
    pub(super) fn end_walk(&mut self, target: &str, current: String) -> String {
        let newest = self.entries.len();
        let pos = std::mem::replace(&mut self.pos, newest);
        let held = std::mem::take(&mut self.held);
        self.left.remove(target);
        if pos >= newest {
            return current;
        }
        let draft = held.get(&newest).filter(|draft| !draft.is_empty());
        let kept = draft.unwrap_or(&current).clone();
        // Old prompts that were only looked at leave nothing to come back to.
        let edited = self.entries[pos] != current || held.keys().any(|&at| at != newest);
        if !edited {
            return kept;
        }
        let walk = Walk {
            pos,
            held,
            shown: current,
            newest,
            kept: kept.clone(),
        };
        self.left.insert(target.to_string(), walk);
        kept
    }

    /// Pick up the walk `target`'s box was left in, returning the text to show:
    /// what it showed then, or its kept `draft` when there is no walk to resume.
    pub(super) fn resume_walk(&mut self, target: &str, draft: String) -> String {
        let walk = self.left.remove(target).filter(|walk| walk.kept == draft);
        let Some(mut walk) = walk else {
            return draft;
        };
        if let Some(draft) = walk.held.remove(&walk.newest) {
            walk.held.insert(self.entries.len(), draft);
        }
        self.pos = walk.pos;
        self.held = walk.held;
        walk.shown
    }

    fn leave(&mut self, current: &str) {
        if self
            .entries
            .get(self.pos)
            .is_some_and(|entry| entry == current)
        {
            self.held.remove(&self.pos);
        } else {
            self.held.insert(self.pos, current.to_string());
        }
    }

    fn shown(&self) -> String {
        self.held
            .get(&self.pos)
            .or_else(|| self.entries.get(self.pos))
            .cloned()
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bulky_pastes_chip_and_round_trip_at_submit() {
        // Short pastes stay raw — chipping them would hide what you pasted.
        assert!(!is_bulky("a short line"));
        assert!(!is_bulky(&"line\n".repeat(9)));
        // Too many lines, or one very long line, collapses.
        let many = "line\n".repeat(40);
        assert!(is_bulky(&many));
        let long = "x".repeat(1500);
        assert!(is_bulky(&long));

        // The chip says how big the paste was, and expands back verbatim.
        let label = stage_paste(&many);
        assert!(label.starts_with("[Paste #"), "{label}");
        assert!(label.contains("+40 lines"), "{label}");
        assert_eq!(
            expand_pastes(&format!("fix this:\n{label}")),
            format!("fix this:\n{many}")
        );

        // A single long line is measured in characters instead.
        let long_label = stage_paste(&long);
        assert!(long_label.contains("1500 chars"), "{long_label}");
        assert_eq!(expand_pastes(&long_label), long);

        // Text with no chips (or an unknown one) passes through untouched.
        assert_eq!(expand_pastes("no chips here"), "no chips here");
        assert_eq!(
            expand_pastes("[Paste #99999, +2 lines]"),
            "[Paste #99999, +2 lines]"
        );
    }

    fn typed(text: &str) -> Composer {
        let mut c = Composer::new();
        for ch in text.chars() {
            c.insert_char(ch);
        }
        c
    }

    #[test]
    fn insert_appends_and_advances_caret() {
        let c = typed("hi");
        assert_eq!(c.chars().iter().collect::<String>(), "hi");
        assert_eq!(c.cursor(), 2);
        assert!(!c.is_empty());
    }

    #[test]
    fn newline_splits_into_lines() {
        let mut c = typed("ab");
        c.insert_newline();
        c.insert_char('c');
        assert_eq!(c.text(), "ab\nc");
        assert_eq!(c.lines(), vec!["ab".to_string(), "c".to_string()]);
        assert_eq!(c.line_col(), (1, 1));
    }

    #[test]
    fn home_end_line_relative_and_single_line_unchanged() {
        let mut c = typed("ab");
        c.insert_newline();
        c.insert_char('c');
        c.insert_char('d'); // "ab\ncd"
        c.move_home();
        assert_eq!(c.line_col(), (1, 0));
        c.move_end();
        assert_eq!(c.line_col(), (1, 2));

        let mut s = typed("hello");
        s.move_home();
        assert_eq!(s.cursor(), 0);
        s.move_end();
        assert_eq!(s.cursor(), 5);
    }

    #[test]
    fn history_walks_back_and_restores_the_draft() {
        let mut h = History::with_entries(vec!["first".into(), "second".into()]);
        assert_eq!(h.prev("typing…").as_deref(), Some("second"));
        assert_eq!(h.prev("second").as_deref(), Some("first"));
        assert_eq!(h.prev("first"), None); // oldest
        assert_eq!(h.next("first").as_deref(), Some("second"));
        assert_eq!(h.next("second").as_deref(), Some("typing…")); // draft restored
        assert_eq!(h.next("typing…"), None);
        assert_eq!(h.pos, h.entries.len()); // back at the live draft
    }

    #[test]
    fn history_dedupes_consecutive_and_resets() {
        let mut h = History::default();
        h.push("a");
        h.push("a");
        h.push("b");
        assert_eq!(h.entries, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(h.pos, h.entries.len());
        h.prev("typing");
        h.push("c");
        assert_eq!(h.pos, h.entries.len());
        assert!(h.held.is_empty());
    }

    #[test]
    fn insert_respects_caret_position() {
        let mut c = typed("ac");
        c.move_left(); // between a and c
        c.insert_char('b');
        assert_eq!(c.chars().iter().collect::<String>(), "abc");
        assert_eq!(c.cursor(), 2);
    }

    #[test]
    fn backspace_deletes_before_caret_and_guards_start() {
        let mut c = typed("ab");
        c.backspace();
        assert_eq!(c.chars().iter().collect::<String>(), "a");
        c.backspace();
        assert!(c.is_empty());
        c.backspace(); // no-op at start
        assert!(c.is_empty());
        assert_eq!(c.cursor(), 0);
    }

    #[test]
    fn delete_removes_at_caret_and_guards_end() {
        let mut c = typed("abc");
        c.move_home();
        c.delete();
        assert_eq!(c.chars().iter().collect::<String>(), "bc");
        assert_eq!(c.cursor(), 0);
        c.move_end();
        c.delete(); // no-op at end
        assert_eq!(c.chars().iter().collect::<String>(), "bc");
    }

    #[test]
    fn cursor_movement_clamps_at_both_edges() {
        let mut c = typed("ab");
        c.move_end();
        assert_eq!(c.cursor(), 2);
        c.move_right(); // clamp at end
        assert_eq!(c.cursor(), 2);
        c.move_home();
        assert_eq!(c.cursor(), 0);
        c.move_left(); // clamp at start
        assert_eq!(c.cursor(), 0);
    }

    #[test]
    fn take_returns_line_and_clears() {
        let mut c = typed("send me");
        assert_eq!(c.take(), "send me");
        assert!(c.is_empty());
        assert_eq!(c.cursor(), 0);
        // A fresh take after clearing yields an empty line.
        assert_eq!(c.take(), "");
    }

    #[test]
    fn editing_handles_unicode_by_char_not_byte() {
        let mut c = typed("café");
        assert_eq!(c.cursor(), 4);
        c.backspace();
        assert_eq!(c.chars().iter().collect::<String>(), "caf");
        c.insert_char('é');
        assert_eq!(c.take(), "café");
    }

    #[test]
    fn word_left_and_right_hop_between_words() {
        let mut c = typed("fix the-bug now");
        c.move_word_left();
        assert_eq!(c.cursor(), 12); // before "now"
        c.move_word_left();
        assert_eq!(c.cursor(), 8); // before "bug"
        c.move_word_left();
        assert_eq!(c.cursor(), 4); // before "the"
        c.move_word_left();
        assert_eq!(c.cursor(), 0);
        c.move_word_left(); // clamp at start
        assert_eq!(c.cursor(), 0);
        c.move_word_right();
        assert_eq!(c.cursor(), 3); // after "fix"
        c.move_word_right();
        assert_eq!(c.cursor(), 7); // after "the"
        c.move_word_right();
        c.move_word_right();
        assert_eq!(c.cursor(), 15); // after "now"
        c.move_word_right(); // clamp at end
        assert_eq!(c.cursor(), 15);
    }

    #[test]
    fn moving_between_rows_keeps_the_column_across_wide_characters() {
        let mut c = typed("日本語ab");
        assert!(c.move_row(true, 6));
        assert_eq!(c.cursor(), 1, "column 2 is just past the first glyph");
        assert!(c.move_row(false, 6));
        assert_eq!(c.cursor(), 5);
    }

    #[test]
    fn delete_word_back_and_forward() {
        let mut c = typed("run the tests");
        c.delete_word_back();
        assert_eq!(c.text(), "run the ");
        c.delete_word_back();
        assert_eq!(c.text(), "run ");

        let mut c = typed("run the tests");
        c.move_home();
        c.delete_word_forward();
        assert_eq!(c.text(), " the tests");
        assert_eq!(c.cursor(), 0);
        c.delete_word_forward();
        assert_eq!(c.text(), " tests");
    }

    #[test]
    fn kill_to_end_and_start_are_line_relative() {
        let mut c = typed("hello world");
        for _ in 0..5 {
            c.move_left(); // caret after "hello "
        }
        c.kill_to_end();
        assert_eq!(c.text(), "hello ");
        c.kill_to_start();
        assert_eq!(c.text(), "");

        // On a multi-line buffer the kill stops at the line boundary; a second
        // C-k at line end joins the lines (deletes the newline).
        let mut c = typed("one\ntwo");
        c.move_row(true, 80);
        c.move_end();
        c.kill_to_end();
        assert_eq!(c.text(), "onetwo");

        let mut c = typed("one\ntwo");
        c.move_row(true, 80);
        c.move_home();
        c.kill_to_end();
        assert_eq!(c.text(), "\ntwo");
    }

    #[test]
    fn seeded_composer_loads_text_with_caret_at_end() {
        let mut c = Composer::seeded("hello");
        assert_eq!(c.cursor(), 5);
        c.backspace();
        assert_eq!(c.take(), "hell");
        // Seeding an empty string is a no-op editor.
        assert!(Composer::seeded("").is_empty());
    }
}

#[cfg(test)]
mod chip_tests {
    use super::*;

    #[test]
    fn backspace_and_delete_remove_a_whole_chip() {
        let mut c = Composer::seeded("see [Image #2] now");
        // Caret right after the chip's closing bracket.
        c.cursor = "see [Image #2]".chars().count();
        c.backspace();
        assert_eq!(c.text(), "see  now");
        assert_eq!(c.cursor, 4);

        let mut c = Composer::seeded("[Paste #1, +40 lines] x");
        c.cursor = 3; // inside the chip
        c.delete();
        assert_eq!(c.text(), " x");
        assert_eq!(c.cursor, 0);
    }

    #[test]
    fn ordinary_brackets_are_edited_one_character_at_a_time() {
        let mut c = Composer::seeded("arr[3] and [Note #x]");
        c.cursor = 6;
        c.backspace();
        assert_eq!(c.text(), "arr[3 and [Note #x]");
        let mut c = Composer::seeded("[Note #x]");
        c.cursor = 9;
        c.backspace();
        assert_eq!(c.text(), "[Note #x");
    }
}
