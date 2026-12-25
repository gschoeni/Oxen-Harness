//! A small streaming Markdown renderer for the REPL.
//!
//! Assistant text arrives token-by-token, so we buffer until a line is complete
//! and then render that line — headings, lists, blockquotes, rules, fenced code
//! blocks, and inline spans (bold, italic, `code`, links) — using the Oregon
//! Trail palette. Rendering at line granularity keeps output live while still
//! letting block- and inline-level Markdown render correctly.
//!
//! GFM tables are the exception to line-at-a-time rendering: their rows are
//! buffered (with one line of lookahead to spot the `|---|` delimiter) so we can
//! measure each column and draw an aligned, box-drawn grid once the table ends.
//!
//! The inline grammar is deliberately small and forgiving: `**bold**`,
//! `*italic*`, `` `code` ``, `[text](url)`, and `\`-escapes. Underscores are
//! left literal so identifiers like `my_var` are never mangled. Anything
//! unmatched falls back to plain text.

use std::io::Write;

use crate::theme::Ui;

/// Column alignment parsed from a GFM table's delimiter row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Align {
    Left,
    Center,
    Right,
}

/// A buffered GFM table awaiting enough rows to compute column widths.
struct Table {
    aligns: Vec<Align>,
    header: Vec<String>,
    rows: Vec<Vec<String>>,
}

/// Incrementally renders streamed Markdown to a writer.
pub struct MarkdownStream<W: Write> {
    ui: Ui,
    out: W,
    line: String,
    in_code: bool,
    /// The active code block's syntax highlighter — `Some` only inside a fence
    /// whose language we recognize (and color is on); lines fall back to the
    /// theme's flat code color otherwise.
    hl: Option<crate::highlight::Highlighter>,
    /// A line containing `|` held back until we see whether the next line is a
    /// table delimiter row (e.g. `|---|---|`). GFM tables are only confirmed by
    /// that delimiter, so we need one line of lookahead.
    pending_row: Option<String>,
    /// The table currently being accumulated, flushed when it ends.
    table: Option<Table>,
    /// Blank lines seen since the last rendered content, held back until
    /// content follows. Leading blanks (a model that opens with newlines)
    /// and trailing blanks (one that closes with them) never render, and a
    /// run of blanks collapses to one — a paragraph break is one row.
    pending_blanks: usize,
    /// Whether any content has rendered yet (leading blanks are dropped).
    emitted: bool,
    /// Emit one blank row before the first content (and only if there is
    /// any) — the break that sets streamed text off from the line above it.
    /// Deferred so a reply that turns out to be whitespace-only costs no row.
    leading_break: bool,
    /// Terminal width tables are fitted to; `None` measures the terminal
    /// when a table is drawn.
    width: Option<usize>,
}

impl<W: Write> MarkdownStream<W> {
    pub fn new(ui: Ui, out: W) -> Self {
        Self {
            ui,
            out,
            line: String::new(),
            in_code: false,
            hl: None,
            pending_row: None,
            table: None,
            pending_blanks: 0,
            emitted: false,
            leading_break: false,
            width: None,
        }
    }

    /// Ask for a blank row ahead of the first rendered content (none if the
    /// stream never renders anything).
    /// Fit tables to a terminal `cols` wide (the live TUI knows its width;
    /// without this the terminal is measured when a table is drawn).
    pub fn with_width(mut self, cols: usize) -> Self {
        self.width = Some(cols);
        self
    }

    pub fn with_leading_break(mut self, lead: bool) -> Self {
        self.leading_break = lead;
        self
    }

    /// Whether any content has rendered so far.
    pub fn emitted(&self) -> bool {
        self.emitted
    }

    /// Feed a chunk of streamed text; complete lines render immediately.
    pub fn push(&mut self, text: &str) {
        for ch in text.chars() {
            if ch == '\n' {
                let line = std::mem::take(&mut self.line);
                self.render_line(&line);
            } else {
                self.line.push(ch);
            }
        }
        let _ = self.out.flush();
    }

    /// Flush any buffered partial line and close an unterminated code block.
    pub fn finish(&mut self) {
        if !self.line.is_empty() {
            let line = std::mem::take(&mut self.line);
            self.render_line(&line);
        }
        // A header candidate that never got its delimiter row is just text.
        self.flush_pending_text();
        self.flush_table();
        if self.in_code {
            let _ = writeln!(self.out, "{}", code_close_rule(&self.ui));
            self.in_code = false;
            self.hl = None;
        }
        // Trailing blank lines never render.
        self.pending_blanks = 0;
        let _ = self.out.flush();
    }

    /// Content is about to render: emit the paragraph break the held-back
    /// blank lines stand for (at most one row, none before the first content).
    fn emit_break(&mut self) {
        if (self.emitted && self.pending_blanks > 0) || (!self.emitted && self.leading_break) {
            let _ = writeln!(self.out);
        }
        self.pending_blanks = 0;
        self.emitted = true;
    }

    fn render_line(&mut self, line: &str) {
        let trimmed = line.trim_start();

        // Fenced code block boundaries (flush any open table first).
        if let Some(after_fence) = trimmed.strip_prefix("```") {
            self.flush_pending_text();
            self.flush_table();
            if self.in_code {
                let _ = writeln!(self.out, "{}", code_close_rule(&self.ui));
                self.in_code = false;
                self.hl = None;
            } else {
                let lang = after_fence.trim();
                let label = if lang.is_empty() { "code" } else { lang };
                self.emit_break();
                let _ = writeln!(self.out, "{}", code_open_rule(&self.ui, label));
                self.in_code = true;
                self.hl = self
                    .ui
                    .colored()
                    .then(|| crate::highlight::Highlighter::for_lang(lang))
                    .flatten();
            }
            return;
        }

        if self.in_code {
            // Code is shown verbatim (no inline parsing) and flush-left, with no
            // gutter or indent, so a terminal selection pastes back cleanly.
            // Syntax-highlighted when the fence named a known language,
            // flat code color otherwise.
            let rendered = self
                .hl
                .as_mut()
                .and_then(|h| h.line(line))
                .unwrap_or_else(|| self.ui.code(line));
            let _ = writeln!(self.out, "{rendered}");
            return;
        }

        // --- Table state machine -------------------------------------------
        // Inside a table: keep collecting rows until a non-table line ends it.
        if let Some(table) = self.table.as_mut() {
            if is_table_row(trimmed) {
                let cells = parse_row(line);
                table.rows.push(cells);
                return;
            }
            self.flush_table();
            // Fall through to render the current (non-table) line normally.
        }

        // A header candidate is pending: a delimiter row confirms the table.
        if let Some(header) = self.pending_row.take() {
            if is_delimiter_row(trimmed) {
                self.table = Some(Table {
                    aligns: parse_delimiter(trimmed),
                    header: parse_row(&header),
                    rows: Vec::new(),
                });
                return;
            }
            // Not a table after all — render the held line, then continue.
            self.emit_break();
            let _ = writeln!(self.out, "{}", render_block_line(&self.ui, &header));
        }

        // A fresh line containing `|` might start a table — hold it back.
        if is_table_row(trimmed) {
            self.pending_row = Some(line.to_string());
            return;
        }

        // A blank line is a paragraph break, rendered only once content
        // follows it (see `pending_blanks`).
        if trimmed.is_empty() {
            self.pending_blanks += 1;
            return;
        }
        self.emit_break();
        let _ = writeln!(self.out, "{}", render_block_line(&self.ui, line));
    }

    /// Render a pending header candidate as plain text (it wasn't a table).
    fn flush_pending_text(&mut self) {
        if let Some(header) = self.pending_row.take() {
            self.emit_break();
            let _ = writeln!(self.out, "{}", render_block_line(&self.ui, &header));
        }
    }

    /// Render and clear the buffered table, if any.
    fn flush_table(&mut self) {
        if let Some(table) = self.table.take() {
            self.emit_break();
            let cols = self
                .width
                .unwrap_or_else(|| crossterm::terminal::size().map_or(100, |(c, _)| c as usize));
            // The table is indented two columns; one more is kept free so a
            // row never ends on the last cell, where some terminals wrap.
            let fit = cols.saturating_sub(TABLE_INDENT + 1);
            let _ = write!(self.out, "{}", render_table(&self.ui, &table, fit));
        }
    }
}

/// The rule above a code block, carrying the language label: `── rust ───────`.
/// Code lines themselves render flush-left with no gutter (see `render_line`),
/// so the frame lives entirely above/below the code and a selection of the code
/// pastes back clean.
fn code_open_rule(ui: &Ui, label: &str) -> String {
    format!(
        "{} {} {}",
        ui.brown("──"),
        ui.dim(label),
        ui.brown("──────────")
    )
}

/// The rule closing a code block — same weight as the opening rule, no corners.
fn code_close_rule(ui: &Ui) -> String {
    ui.brown("──────────────")
}

/// Render a single, complete non-code line of Markdown.
fn render_block_line(ui: &Ui, line: &str) -> String {
    let indent: String = line.chars().take_while(|c| *c == ' ').collect();
    let trimmed = &line[indent.len()..];

    // Horizontal rule: a line of only -, *, or _ (3+).
    let is_rule = trimmed.len() >= 3
        && (trimmed.chars().all(|c| c == '-')
            || trimmed.chars().all(|c| c == '*')
            || trimmed.chars().all(|c| c == '_'));
    if is_rule {
        return ui.brown("────────────────────────────────────────");
    }

    // ATX headings (#..######).
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
        let text = trimmed[hashes + 1..].trim_start();
        return format!("{indent}{}", ui.title(&render_inline(ui, text)));
    }

    // Blockquote. A dim `>` rather than a box-drawing bar, so a copied quote is
    // still valid Markdown instead of picking up `│` characters.
    if let Some(rest) = trimmed
        .strip_prefix("> ")
        .or_else(|| trimmed.strip_prefix(">"))
    {
        return format!(
            "{indent}{} {}",
            ui.brown(">"),
            ui.dim(&render_inline(ui, rest))
        );
    }

    // Unordered list item.
    for marker in ["- ", "* ", "+ "] {
        if let Some(rest) = trimmed.strip_prefix(marker) {
            return format!("{indent}{} {}", ui.accent("•"), render_inline(ui, rest));
        }
    }

    // Ordered list item: digits then `. ` or `) `.
    let digits = trimmed.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 {
        let after = &trimmed[digits..];
        if let Some(rest) = after
            .strip_prefix(". ")
            .or_else(|| after.strip_prefix(") "))
        {
            let num = &trimmed[..digits];
            return format!(
                "{indent}{} {}",
                ui.accent(&format!("{num}.")),
                render_inline(ui, rest)
            );
        }
    }

    format!("{indent}{}", render_inline(ui, trimmed))
}

// ===========================================================================
// GFM tables
// ===========================================================================

/// A line that could be part of a table: contains an unescaped `|`.
fn is_table_row(trimmed: &str) -> bool {
    let mut prev = '\0';
    for c in trimmed.chars() {
        if c == '|' && prev != '\\' {
            return true;
        }
        prev = c;
    }
    false
}

/// A GFM delimiter row: every cell is `-`/`:` only (e.g. `|:--|--:|:-:|`).
fn is_delimiter_row(trimmed: &str) -> bool {
    let cells = parse_row(trimmed);
    if cells.is_empty() {
        return false;
    }
    cells.iter().all(|cell| {
        let c = cell.trim();
        !c.is_empty()
            && c.chars().all(|ch| ch == '-' || ch == ':')
            && c.contains('-')
            && c.matches(':').count() <= 2
    })
}

/// Split a table row into trimmed cells, honoring `\|` escapes and stripping
/// the optional leading/trailing pipes.
fn parse_row(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let mut inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    inner = inner.strip_suffix('|').unwrap_or(inner);

    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut prev = '\0';
    for c in inner.chars() {
        if c == '|' && prev != '\\' {
            cells.push(cur.trim().to_string());
            cur = String::new();
        } else if c == '|' && prev == '\\' {
            // Replace the escape with a literal pipe.
            cur.pop();
            cur.push('|');
        } else {
            cur.push(c);
        }
        prev = c;
    }
    cells.push(cur.trim().to_string());
    cells
}

/// Parse alignments from a delimiter row's cells.
fn parse_delimiter(trimmed: &str) -> Vec<Align> {
    parse_row(trimmed)
        .iter()
        .map(|cell| {
            let c = cell.trim();
            let left = c.starts_with(':');
            let right = c.ends_with(':');
            match (left, right) {
                (true, true) => Align::Center,
                (false, true) => Align::Right,
                _ => Align::Left,
            }
        })
        .collect()
}

/// A row's cell at column `c`, or `""` when the row is short.
fn cell(row: &[String], c: usize) -> &str {
    row.get(c).map(|s| s.as_str()).unwrap_or("")
}

/// Columns a rendered table is indented by.
const TABLE_INDENT: usize = 2;
/// The narrowest a wrapped column gets. Below this, words break mid-way so
/// often that a stacked layout reads better (see `render_stacked`).
const MIN_COLUMN: usize = 8;

/// A cell's source split at its explicit line breaks. Models put `<br>` in
/// table cells because a GFM cell can't hold a newline; it means one.
fn cell_lines(source: &str) -> Vec<String> {
    let mut text = source.to_string();
    for tag in ["<br />", "<br/>", "<br>", "<BR>", "<BR/>", "<BR />"] {
        text = text.replace(tag, "\n");
    }
    text.split('\n').map(|l| l.trim().to_string()).collect()
}

/// One cell, styled, as wrapped lines no wider than `width`.
fn cell_rows(ui: &Ui, source: &str, header: bool, width: usize) -> Vec<String> {
    let mut rows = Vec::new();
    for line in cell_lines(source) {
        let mut styled = render_inline(ui, &line);
        if header {
            styled = ui.strong(&styled);
        }
        rows.extend(wrap_styled(&styled, width));
    }
    if rows.is_empty() {
        rows.push(String::new());
    }
    rows
}

/// The widest a cell's content is, unwrapped, line by line.
fn natural_width(ui: &Ui, source: &str) -> usize {
    cell_lines(source)
        .iter()
        .map(|l| display_width(&render_inline(ui, l)))
        .max()
        .unwrap_or(0)
}

/// Share `budget` content columns among columns whose unwrapped widths are
/// `natural`. Columns that fit their fair share keep their natural width;
/// the rest split what's left in proportion to their content, so a long
/// column wraps to about as many lines as the other long ones. `None` when
/// even the narrowest useful columns don't fit.
fn fit_columns(natural: &[usize], budget: usize) -> Option<Vec<usize>> {
    let n = natural.len();
    if natural.iter().sum::<usize>() <= budget {
        return Some(natural.to_vec());
    }
    let floor = |w: usize| w.clamp(1, MIN_COLUMN);
    if natural.iter().map(|w| floor(*w)).sum::<usize>() > budget {
        return None;
    }
    let mut widths = vec![0; n];
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by_key(|&c| natural[c]);
    let mut left = budget;
    let mut settled = 0;
    // Narrow columns, smallest first, keep their width while it's within
    // an even share of what remains.
    for (k, &c) in order.iter().enumerate() {
        let share = left / (n - k);
        if natural[c] > share {
            break;
        }
        widths[c] = natural[c].max(1);
        left -= widths[c];
        settled = k + 1;
    }
    let wide = &order[settled..];
    let total: usize = wide.iter().map(|&c| natural[c]).sum();
    for &c in wide {
        widths[c] = (left * natural[c] / total.max(1)).max(MIN_COLUMN);
    }
    // Floors and rounding can miss the budget either way; settle the
    // difference on the widest columns.
    let mut used: usize = widths.iter().sum();
    let mut by_width: Vec<usize> = wide.to_vec();
    by_width.sort_by_key(|&c| std::cmp::Reverse(widths[c]));
    let mut i = 0;
    while used > budget && !by_width.is_empty() {
        let c = by_width[i % by_width.len()];
        if widths[c] > MIN_COLUMN {
            widths[c] -= 1;
            used -= 1;
        }
        i += 1;
        if i > budget * 4 {
            break;
        }
    }
    if let Some(&c) = by_width.first() {
        widths[c] += budget.saturating_sub(used);
    }
    Some(widths)
}

/// Render a buffered table as an aligned, box-drawn grid (Oregon Trail
/// palette) no wider than `width` columns plus its indent. Cells wrap
/// within their column; a table that can't fit even with narrow columns is
/// stacked, one field per line (see `render_stacked`).
fn render_table(ui: &Ui, table: &Table, width: usize) -> String {
    let ncols = table
        .header
        .len()
        .max(table.rows.iter().map(|r| r.len()).max().unwrap_or(0))
        .max(table.aligns.len())
        .max(1);

    let align = |c: usize| table.aligns.get(c).copied().unwrap_or(Align::Left);

    let natural: Vec<usize> = (0..ncols)
        .map(|c| {
            let rows = table.rows.iter().map(|r| natural_width(ui, cell(r, c)));
            rows.chain(std::iter::once(display_width(
                &ui.strong(&render_inline(ui, cell(&table.header, c))),
            )))
            .max()
            .unwrap_or(1)
            .max(1)
        })
        .collect();
    // `│ ` before each column, ` ` after it, and the closing `│`.
    let frame = 3 * ncols + 1;
    let Some(widths) = fit_columns(&natural, width.saturating_sub(frame)) else {
        return render_stacked(ui, table, ncols, width);
    };

    let lay_out = |row: &[String], header: bool| -> Vec<Vec<String>> {
        (0..ncols)
            .map(|c| cell_rows(ui, cell(row, c), header, widths[c]))
            .collect()
    };
    let header = lay_out(&table.header, true);
    let rows: Vec<Vec<Vec<String>>> = table.rows.iter().map(|r| lay_out(r, false)).collect();
    // Rows that wrap get a rule between them, so each reads as one record.
    let tall = rows.iter().any(|r| r.iter().any(|c| c.len() > 1));

    let border = |left: &str, mid: &str, right: &str| -> String {
        let mut s = String::from(left);
        for (c, w) in widths.iter().enumerate() {
            s.push_str(&"─".repeat(w + 2));
            s.push_str(if c + 1 == ncols { right } else { mid });
        }
        format!("{}{}\n", " ".repeat(TABLE_INDENT), ui.brown(&s))
    };

    let data_row = |cells: &[Vec<String>]| -> String {
        let height = cells.iter().map(Vec::len).max().unwrap_or(1);
        let mut out = String::new();
        for line in 0..height {
            let mut s = format!("{}{}", " ".repeat(TABLE_INDENT), ui.brown("│"));
            for (c, lines) in cells.iter().enumerate() {
                let styled = lines.get(line).map_or("", String::as_str);
                let pad = widths[c].saturating_sub(display_width(styled));
                let body = match align(c) {
                    Align::Left => format!("{styled}{}", " ".repeat(pad)),
                    Align::Right => format!("{}{styled}", " ".repeat(pad)),
                    Align::Center => {
                        let l = pad / 2;
                        format!("{}{styled}{}", " ".repeat(l), " ".repeat(pad - l))
                    }
                };
                s.push_str(&format!(" {body} {}", ui.brown("│")));
            }
            out.push_str(&s);
            out.push('\n');
        }
        out
    };

    let mut out = String::new();
    out.push_str(&border("┌", "┬", "┐"));
    out.push_str(&data_row(&header));
    out.push_str(&border("├", "┼", "┤"));
    for (i, row) in rows.iter().enumerate() {
        if tall && i > 0 {
            out.push_str(&border("├", "┼", "┤"));
        }
        out.push_str(&data_row(row));
    }
    out.push_str(&border("└", "┴", "┘"));
    out
}

/// A table too wide for the terminal even with narrow columns, as one
/// record per row: each field on its own line under its header, wrapped to
/// `width`, with a rule between records.
fn render_stacked(ui: &Ui, table: &Table, ncols: usize, width: usize) -> String {
    let indent = " ".repeat(TABLE_INDENT);
    let rule = format!("{indent}{}\n", ui.brown(&"─".repeat(width.clamp(1, 40))));
    let mut out = String::new();
    for (i, row) in table.rows.iter().enumerate() {
        if i > 0 {
            out.push_str(&rule);
        }
        for c in 0..ncols {
            let name = render_inline(ui, cell(&table.header, c));
            out.push_str(&format!("{indent}{}\n", ui.brown(&ui.strong(&name))));
            for line in cell_rows(ui, cell(row, c), false, width.saturating_sub(2).max(1)) {
                out.push_str(&format!("{indent}  {line}\n"));
            }
        }
    }
    out
}

/// Word-wrap a styled line to `width` visible columns. Escape sequences
/// take no width and are never split; styling (SGR) and an open OSC 8 link
/// carry over a break, closed at the end of one line and reopened at the
/// start of the next, so each line stands alone. Words longer than `width`
/// are broken.
pub(crate) fn wrap_styled(styled: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    // Split into escape sequences and visible characters.
    enum Piece {
        Esc(String),
        Char(char),
    }
    let mut pieces = Vec::new();
    let mut chars = styled.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            pieces.push(Piece::Char(c));
            continue;
        }
        let mut seq = String::from(c);
        match chars.next() {
            Some('[') => {
                seq.push('[');
                for c in chars.by_ref() {
                    seq.push(c);
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                seq.push(']');
                while let Some(c) = chars.next() {
                    seq.push(c);
                    if c == '\x07' {
                        break;
                    }
                    if c == '\x1b' && chars.peek() == Some(&'\\') {
                        seq.push('\\');
                        chars.next();
                        break;
                    }
                }
            }
            Some(other) => seq.push(other),
            None => {}
        }
        pieces.push(Piece::Esc(seq));
    }

    let mut lines = Vec::new();
    let mut line = String::new();
    let mut used = 0usize;
    // Styling in force: SGR sequences since the last reset, and an open link.
    let mut sgr: Vec<String> = Vec::new();
    let mut link: Option<String> = None;
    let mut word = String::new();
    let mut word_width = 0usize;

    fn track(seq: &str, sgr: &mut Vec<String>, link: &mut Option<String>) {
        if let Some(body) = seq.strip_prefix("\x1b[").and_then(|b| b.strip_suffix('m')) {
            if body.is_empty() || body == "0" {
                sgr.clear();
            } else {
                sgr.push(seq.to_string());
            }
        } else if let Some(rest) = seq.strip_prefix("\x1b]8;") {
            let url = rest.split_once(';').map_or("", |(_, u)| u);
            let url = url.trim_end_matches('\x07').trim_end_matches("\x1b\\");
            *link = (!url.is_empty()).then(|| seq.to_string());
        }
    }
    let close = |line: &mut String, sgr: &[String], link: &Option<String>| {
        if link.is_some() {
            line.push_str("\x1b]8;;\x1b\\");
        }
        if !sgr.is_empty() {
            line.push_str("\x1b[0m");
        }
    };
    let reopen = |sgr: &[String], link: &Option<String>| -> String {
        let mut s: String = sgr.concat();
        if let Some(open) = link {
            s.push_str(open);
        }
        s
    };

    // Styling as it stood where the pending word began, for a break before it.
    let mut word_sgr: Vec<String> = Vec::new();
    let mut word_link: Option<String> = None;
    let flush_word = |line: &mut String,
                      used: &mut usize,
                      lines: &mut Vec<String>,
                      word: &mut String,
                      word_width: &mut usize,
                      at_start: (&Vec<String>, &Option<String>)| {
        if word.is_empty() {
            return;
        }
        // The space before it, unless the line is fresh.
        let space = usize::from(*used > 0);
        if *used + space + *word_width > width && *used > 0 {
            close(line, at_start.0, at_start.1);
            lines.push(std::mem::take(line));
            *line = reopen(at_start.0, at_start.1);
            *used = 0;
        } else if space == 1 {
            line.push(' ');
            *used += 1;
        }
        line.push_str(word);
        *used += *word_width;
        word.clear();
        *word_width = 0;
    };

    for piece in pieces {
        match piece {
            Piece::Esc(seq) => {
                track(&seq, &mut sgr, &mut link);
                word.push_str(&seq);
            }
            Piece::Char(c) if c.is_whitespace() => {
                flush_word(
                    &mut line,
                    &mut used,
                    &mut lines,
                    &mut word,
                    &mut word_width,
                    (&word_sgr, &word_link),
                );
                word_sgr = sgr.clone();
                word_link = link.clone();
            }
            Piece::Char(c) => {
                let w = crate::width::char_width(c);
                // A word wider than the whole line breaks where it must.
                if word_width + w > width {
                    flush_word(
                        &mut line,
                        &mut used,
                        &mut lines,
                        &mut word,
                        &mut word_width,
                        (&word_sgr, &word_link),
                    );
                    close(&mut line, &sgr, &link);
                    lines.push(std::mem::take(&mut line));
                    line = reopen(&sgr, &link);
                    used = 0;
                    word_sgr = sgr.clone();
                    word_link = link.clone();
                }
                if word.is_empty() {
                    word_sgr = sgr.clone();
                    word_link = link.clone();
                }
                word.push(c);
                word_width += w;
            }
        }
    }
    flush_word(
        &mut line,
        &mut used,
        &mut lines,
        &mut word,
        &mut word_width,
        (&word_sgr, &word_link),
    );
    lines.push(line);
    lines
}

/// Count visible columns in a string, skipping ANSI CSI escape sequences so
/// styled cells pad to the correct width. Cell-based (CJK/emoji span two).
fn display_width(s: &str) -> usize {
    crate::width::display_width(s)
}

/// Render inline Markdown spans within a line.
fn render_inline(ui: &Ui, s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    let mut out = String::new();
    let mut i = 0;

    while i < n {
        let c = chars[i];
        match c {
            // Backslash escape: emit the next char literally.
            '\\' if i + 1 < n => {
                out.push(chars[i + 1]);
                i += 2;
            }
            // Inline code: `code` (no nested formatting).
            '`' => {
                if let Some(close) = find(&chars, '`', i + 1) {
                    let span: String = chars[i + 1..close].iter().collect();
                    out.push_str(&ui.code(&span));
                    i = close + 1;
                } else {
                    out.push(c);
                    i += 1;
                }
            }
            // Bold (**) or italic (*).
            '*' => {
                if i + 1 < n && chars[i + 1] == '*' {
                    if let Some(close) = find_pair(&chars, '*', i + 2) {
                        let span: String = chars[i + 2..close].iter().collect();
                        out.push_str(&ui.strong(&render_inline(ui, &span)));
                        i = close + 2;
                        continue;
                    }
                    out.push(c);
                    i += 1;
                } else if let Some(close) = find(&chars, '*', i + 1) {
                    let span: String = chars[i + 1..close].iter().collect();
                    out.push_str(&ui.em(&span));
                    i = close + 1;
                } else {
                    out.push(c);
                    i += 1;
                }
            }
            // Link: [text](url).
            '[' => {
                if let Some(rendered) = parse_link(ui, &chars, i) {
                    out.push_str(&rendered.0);
                    i = rendered.1;
                } else {
                    out.push(c);
                    i += 1;
                }
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// Find the next occurrence of `target` at or after `from`.
fn find(chars: &[char], target: char, from: usize) -> Option<usize> {
    (from..chars.len()).find(|&j| chars[j] == target)
}

/// Find the next `cc` pair (e.g. `**`) at or after `from`.
fn find_pair(chars: &[char], target: char, from: usize) -> Option<usize> {
    let mut j = from;
    while j + 1 < chars.len() {
        if chars[j] == target && chars[j + 1] == target {
            return Some(j);
        }
        j += 1;
    }
    None
}

/// Parse `[text](url)` starting at `start` (`chars[start] == '['`).
/// Returns the rendered link and the index just past the closing `)`.
fn parse_link(ui: &Ui, chars: &[char], start: usize) -> Option<(String, usize)> {
    let close_bracket = find(chars, ']', start + 1)?;
    if chars.get(close_bracket + 1) != Some(&'(') {
        return None;
    }
    let close_paren = find(chars, ')', close_bracket + 2)?;
    let text: String = chars[start + 1..close_bracket].iter().collect();
    let url: String = chars[close_bracket + 2..close_paren].iter().collect();
    let rendered = ui.markdown_link(&text, &url);
    Some((rendered, close_paren + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Ui;

    fn ui() -> Ui {
        Ui::plain()
    }

    fn render(input: &str) -> String {
        let mut buf: Vec<u8> = Vec::new();
        let mut md = MarkdownStream::new(ui(), &mut buf);
        md.push(input);
        md.finish();
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn inline_styles_strip_markers_in_plain_mode() {
        assert_eq!(render_inline(&ui(), "a **bold** b"), "a bold b");
        assert_eq!(render_inline(&ui(), "a *italic* b"), "a italic b");
        assert_eq!(render_inline(&ui(), "use `code` here"), "use code here");
    }

    #[test]
    fn nested_bold_then_code() {
        // Bold around code keeps the code content.
        assert_eq!(render_inline(&ui(), "**`x`**"), "x");
    }

    #[test]
    fn link_renders_text_and_url() {
        assert_eq!(
            render_inline(&ui(), "see [Oxen](https://oxen.ai)"),
            "see Oxen (https://oxen.ai)"
        );
    }

    #[test]
    fn escape_keeps_literal_marker() {
        assert_eq!(render_inline(&ui(), r"a \* b"), "a * b");
    }

    #[test]
    fn underscores_are_left_literal() {
        assert_eq!(render_inline(&ui(), "call my_var_name"), "call my_var_name");
    }

    #[test]
    fn heading_strips_hashes() {
        assert_eq!(render_block_line(&ui(), "## Title here"), "Title here");
    }

    #[test]
    fn unordered_list_uses_bullet() {
        assert_eq!(render_block_line(&ui(), "- item"), "• item");
    }

    #[test]
    fn ordered_list_keeps_number() {
        assert_eq!(render_block_line(&ui(), "3. third"), "3. third");
    }

    #[test]
    fn blockquote_gets_copyable_marker() {
        // `>` (not a box-drawing bar) so a copied quote is still valid Markdown.
        assert_eq!(render_block_line(&ui(), "> quoted"), "> quoted");
    }

    #[test]
    fn horizontal_rule_renders_a_line() {
        let out = render_block_line(&ui(), "---");
        assert!(out.chars().all(|c| c == '─'));
    }

    #[test]
    fn fenced_code_block_is_flush_left_with_no_side_bars() {
        let out = render("```rust\nfn main() {}\n```\n");
        // The language label lives in the rule above the code.
        assert!(out.contains("rust"));
        // Code lines carry no gutter, bar, or indent — a terminal selection of
        // the block pastes back exactly as written (and is not inline-parsed).
        assert!(out.lines().any(|l| l == "fn main() {}"), "got:\n{out}");
        assert!(!out.contains('│'), "no side bars expected:\n{out}");
        assert!(!out.contains('┌') && !out.contains('└'));
    }

    #[test]
    fn fenced_code_is_syntax_highlighted_when_color_is_on() {
        let ui = Ui::with(true, std::sync::Arc::new(harness_theme::Theme::default()));
        let mut buf: Vec<u8> = Vec::new();
        let mut md = MarkdownStream::new(ui, &mut buf);
        md.push("```rust\nfn main() {}\n```\n");
        md.finish();
        let out = String::from_utf8(buf).unwrap();
        let code_line = out
            .lines()
            .find(|l| l.contains("fn"))
            .expect("code line rendered");
        // Token-level coloring: the line carries multiple truecolor spans, not
        // the single flat ui.code() wrap.
        assert!(
            code_line.matches("\x1b[38;2;").count() >= 2,
            "expected multiple token spans: {code_line:?}"
        );
        // The visible text survives untouched (flush-left, copy-clean).
        let stripped: String = {
            let mut s = String::new();
            let mut chars = code_line.chars();
            while let Some(c) = chars.next() {
                if c == '\x1b' {
                    for n in chars.by_ref() {
                        if n.is_ascii_alphabetic() {
                            break;
                        }
                    }
                } else {
                    s.push(c);
                }
            }
            s
        };
        assert_eq!(stripped, "fn main() {}");
    }

    #[test]
    fn unknown_fence_language_falls_back_to_flat_code_color() {
        let ui = Ui::with(true, std::sync::Arc::new(harness_theme::Theme::default()));
        let mut buf: Vec<u8> = Vec::new();
        let mut md = MarkdownStream::new(ui, &mut buf);
        md.push("```made-up-lang\nsome text here\n```\n");
        md.finish();
        let out = String::from_utf8(buf).unwrap();
        let code_line = out
            .lines()
            .find(|l| l.contains("some text"))
            .expect("code line rendered");
        // Exactly one span: the theme's flat code color.
        assert_eq!(code_line.matches("\x1b[38;2;").count(), 1);
    }

    #[test]
    fn partial_line_flushes_on_finish() {
        // No trailing newline — must still appear after finish().
        assert_eq!(render("final words"), "final words\n");
    }

    #[test]
    fn leading_and_trailing_blank_lines_never_render() {
        // A model that opens or closes its reply with newlines must not put
        // empty rows into the transcript — the renderer around the stream
        // owns the spacing between blocks.
        assert_eq!(render("\n\n\nhello\n\n\n"), "hello\n");
        assert_eq!(render("\n"), "");
    }

    #[test]
    fn a_leading_break_renders_only_ahead_of_real_content() {
        let render_lead = |input: &str| {
            let mut buf: Vec<u8> = Vec::new();
            let mut md = MarkdownStream::new(ui(), &mut buf).with_leading_break(true);
            md.push(input);
            md.finish();
            String::from_utf8(buf).unwrap()
        };
        assert_eq!(render_lead("\n\nhello\n"), "\nhello\n");
        assert_eq!(render_lead("\n\n"), "");
        assert_eq!(render_lead(""), "");
    }

    #[test]
    fn runs_of_blank_lines_collapse_to_one_paragraph_break() {
        assert_eq!(render("one\n\n\n\ntwo\n"), "one\n\ntwo\n");
        // Blank lines arriving one token at a time behave the same.
        let mut buf: Vec<u8> = Vec::new();
        let mut md = MarkdownStream::new(ui(), &mut buf);
        for t in ["\n", "one", "\n", "\n", "\n", "two", "\n", "\n"] {
            md.push(t);
        }
        md.finish();
        assert_eq!(String::from_utf8(buf).unwrap(), "one\n\ntwo\n");
    }

    #[test]
    fn blank_lines_inside_code_blocks_are_kept_verbatim() {
        let out = render("```\na\n\n\nb\n```\n");
        let lines: Vec<&str> = out.lines().collect();
        // open rule, a, blank, blank, b, close rule
        assert_eq!(lines.len(), 6, "got:\n{out}");
        assert_eq!(lines[1], "a");
        assert_eq!(lines[2], "");
        assert_eq!(lines[3], "");
        assert_eq!(lines[4], "b");
    }

    #[test]
    fn a_blank_line_before_a_table_or_code_block_still_breaks_the_paragraph() {
        let out = render("intro\n\n```\nx\n```\n");
        assert!(out.starts_with("intro\n\n"), "got:\n{out}");
        let out = render("intro\n\n| a | b |\n|---|---|\n| 1 | 2 |\n");
        assert!(out.starts_with("intro\n\n"), "got:\n{out}");
    }

    #[test]
    fn list_preserves_indentation() {
        assert_eq!(render_block_line(&ui(), "  - nested"), "  • nested");
    }

    #[test]
    fn delimiter_row_is_detected() {
        assert!(is_delimiter_row("|---|:--:|--:|"));
        assert!(is_delimiter_row("--- | ---"));
        assert!(!is_delimiter_row("| a | b |"));
        assert!(!is_delimiter_row("| --- | x |"));
    }

    #[test]
    fn parse_row_splits_and_trims_and_unescapes() {
        assert_eq!(parse_row("| a | b |"), vec!["a", "b"]);
        assert_eq!(parse_row("a|b|c"), vec!["a", "b", "c"]);
        assert_eq!(parse_row(r"| a \| b | c |"), vec!["a | b", "c"]);
    }

    #[test]
    fn display_width_ignores_ansi_escapes() {
        assert_eq!(display_width("hi"), 2);
        assert_eq!(display_width("\x1b[1mhi\x1b[0m"), 2);
        assert_eq!(display_width("\x1b[38;2;1;2;3mX\x1b[0m"), 1);
    }

    #[test]
    fn table_renders_an_aligned_box() {
        let out = render(
            "| Crate | Responsibility |\n|-------|----------------|\n| harness-core | Shared types |\n",
        );
        // Box-drawing frame is present.
        assert!(out.contains('┌') && out.contains('┐'));
        assert!(out.contains('├') && out.contains('┼') && out.contains('┤'));
        assert!(out.contains('└') && out.contains('┴') && out.contains('┘'));
        assert!(out.contains("Crate"));
        assert!(out.contains("harness-core"));
        // Raw Markdown pipes/dashes must not leak through.
        assert!(!out.contains("|---"));

        // Every rendered table line shares the same visible width (columns line up).
        let widths: Vec<usize> = out
            .lines()
            .filter(|l| l.contains('│') || l.contains('┼') || l.contains('┬') || l.contains('┴'))
            .map(display_width)
            .collect();
        assert!(widths.len() >= 5, "expected 5 table lines, got {widths:?}");
        assert!(
            widths.iter().all(|w| *w == widths[0]),
            "table lines misaligned: {widths:?}"
        );
    }

    #[test]
    fn table_right_alignment_hugs_the_border() {
        let out = render("| Name | Score |\n|:-----|------:|\n| ab | 7 |\n");
        // The right-aligned value sits flush against the closing border.
        assert!(
            out.lines().any(|l| l.contains("7 │")),
            "expected right-aligned 7, got:\n{out}"
        );
    }

    /// The shape that broke: three columns, the last holding paragraphs
    /// with inline code and `<br>` breaks, far wider than any terminal.
    const WIDE_TABLE: &str = "| Advice Item | Valid? | Actual State in Code |\n\
| :--- | :--- | :--- |\n\
| **Stable IDs + end-to-end pairing audit (source → tokenization → latent cache → collation → model)** | **Valid — CRITICAL GAP** | `EncodedOmniExample` has `clip_id` (`overfit_omni_av.py:244`), **but there is no real tokenizer or text encoder anywhere in training**. Both scripts replace captions with seeded tensors, so the clip id alone makes their text embeddings orthogonal. |\n\
| **Check stale cache entries, caption truncation, frame order, FPS** | **Valid — catches real issues** | • **Stale cache bug confirmed (`scripts/build_omni_overfit_dataset.py:213-266`):** a rerun keeps the wrong windowed start.<br>• **Latent scaling:** video VAE applies `(z - latents_mean) / latents_std`.<br>• **Frame order:** checked in one script, missing in `overfit_omni_av.py`. averyveryveryverylongidentifierthatcannotbreakanywherewhatsoeverinthecell |\n";

    fn render_at(input: &str, cols: usize) -> String {
        let mut buf = Vec::new();
        {
            let mut md = MarkdownStream::new(ui(), &mut buf).with_width(cols);
            md.push(input);
            md.finish();
        }
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn a_table_wider_than_the_terminal_wraps_inside_its_columns() {
        for cols in [200, 120, 80] {
            let out = render_at(WIDE_TABLE, cols);
            let table: Vec<&str> = out.lines().filter(|l| !l.trim().is_empty()).collect();
            let first = display_width(table[0]);
            for line in &table {
                assert!(
                    display_width(line) < cols,
                    "{cols} cols, too wide: {line:?}"
                );
                assert_eq!(
                    display_width(line),
                    first,
                    "{cols} cols, misaligned:\n{out}"
                );
            }
            assert!(!out.contains("<br>"), "{out}");
            // A `<br>` starts a new line inside the cell.
            assert!(
                table
                    .iter()
                    .any(|l| l.contains("│ • Latent scaling:") || l.contains("• Latent")),
                "{out}"
            );
            // Wrapped rows are set apart by a rule.
            assert!(
                table.iter().filter(|l| l.contains('┼')).count() >= 2,
                "{out}"
            );
            for word in ["EncodedOmniExample", "orthogonal.", "averyvery", "Valid?"] {
                assert!(out.contains(word), "{cols} cols lost {word:?}:\n{out}");
            }
        }
    }

    #[test]
    fn a_terminal_too_narrow_for_columns_stacks_the_table() {
        let out = render_at(WIDE_TABLE, 30);
        assert!(!out.contains('│'), "{out}");
        assert!(out.lines().all(|l| display_width(l) <= 30), "{out}");
        assert!(out.contains("Advice Item") && out.contains("Actual State in Code"));
        assert!(out.contains("orthogonal."));
    }

    #[test]
    fn a_table_that_fits_is_drawn_as_before() {
        let input = "| Name | Score |\n|:-----|------:|\n| ab | 7 |\n";
        assert_eq!(render_at(input, 100), render(input));
        assert_eq!(render_at(input, 100).lines().count(), 5);
    }

    #[test]
    fn wrapping_carries_styling_and_links_across_the_break() {
        let lines = wrap_styled("\x1b[32mhello world\x1b[0m done", 5);
        assert_eq!(
            lines,
            ["\x1b[32mhello\x1b[0m", "\x1b[32mworld\x1b[0m", "done"],
            "{lines:?}"
        );
        let link = "\x1b]8;;https://x.y\x1b\\two words\x1b]8;;\x1b\\";
        let lines = wrap_styled(link, 5);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].starts_with("\x1b]8;;https://x.y\x1b\\two"),
            "{lines:?}"
        );
        assert!(
            lines[0].ends_with("\x1b]8;;\x1b\\"),
            "the link closes: {lines:?}"
        );
        assert!(
            lines[1].starts_with("\x1b]8;;https://x.y\x1b\\words"),
            "reopens: {lines:?}"
        );
        assert_eq!(wrap_styled("abcdefghij", 4), ["abcd", "efgh", "ij"]);
    }

    #[test]
    fn columns_share_space_by_content() {
        assert_eq!(fit_columns(&[5, 10], 40), Some(vec![5, 10]));
        let w = fit_columns(&[200, 30, 900], 150).unwrap();
        assert_eq!(w.iter().sum::<usize>(), 150, "{w:?}");
        assert_eq!(w[1], 30, "a narrow column keeps its width: {w:?}");
        assert!(w[2] > w[0] * 3, "the longest column gets most room: {w:?}");
        assert_eq!(fit_columns(&[50, 50, 50], 20), None);
    }

    #[test]
    fn lone_pipe_line_is_not_treated_as_a_table() {
        // A pipe in prose, with no delimiter row, renders literally.
        assert_eq!(render("a | b\n"), "a | b\n");
    }

    #[test]
    fn links_become_osc8_hyperlinks_when_the_terminal_takes_them() {
        let ui = Ui::plain().with_hyperlinks(true);
        let (rendered, _) =
            parse_link(&ui, &"[docs](https://x.y/z)".chars().collect::<Vec<_>>(), 0).unwrap();
        assert_eq!(rendered, "\x1b]8;;https://x.y/z\x1b\\docs\x1b]8;;\x1b\\");
        let plain = Ui::plain();
        let (rendered, _) = parse_link(
            &plain,
            &"[docs](https://x.y/z)".chars().collect::<Vec<_>>(),
            0,
        )
        .unwrap();
        assert_eq!(rendered, "docs (https://x.y/z)");
    }
}
