//! `edit_file` — exact-text replacement, one hunk or many.
//!
//! Match every hunk against the original text before stitching the file
//! together in one pass. A swap works, and a bad hunk leaves the file
//! untouched. Line endings and a leading BOM survive the round trip.
//! Refuse edits to unseen regions or files changed since the last read.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;

use crate::sandbox::Workspace;
use crate::{CallContext, ToolError, TypedTool};

use super::relative_to;
use super::state::{self, FileState};
use super::EDIT_FILE_TOOL;
use super::{edit_diagnostics, syntax};

/// Replace an exact, unique string in a file (like a precise patch).
pub struct EditFileTool {
    workspace: Workspace,
    state: Arc<FileState>,
}

impl EditFileTool {
    /// A standalone edit tool with its own (ungated) session state.
    pub fn new(workspace: Workspace) -> Self {
        Self::with_state(workspace, FileState::ungated())
    }

    /// An edit tool sharing session state with `read_file`, so it can tell a
    /// file the model has seen from one that moved underneath it.
    pub fn with_state(workspace: Workspace, state: Arc<FileState>) -> Self {
        Self { workspace, state }
    }

    fn relative(&self, resolved: &Path) -> std::path::PathBuf {
        relative_to(&self.workspace, resolved)
    }
}

/// One replacement within an `edit_file` call: anchored by exact text
/// (`old_string`) or by line number (`line_start`/`line_end`,
/// `insert_after_line`).
#[derive(Deserialize, schemars::JsonSchema)]
pub struct Replacement {
    /// Exact text to find (the real file content — no line-number prefix).
    #[serde(default)]
    pub old_string: String,
    /// The replacement text.
    #[serde(default)]
    pub new_string: String,
    /// Replace every occurrence instead of requiring a unique match.
    #[serde(default)]
    pub replace_all: bool,
    /// Or anchor by line: first line (1-based, from `read_file`'s numbers) of
    /// the range `new_string` replaces; leave `old_string` empty. An empty
    /// `new_string` deletes the range. Omit line fields when anchoring by text.
    pub line_start: Option<usize>,
    /// Last line of that range, inclusive (default: `line_start`).
    pub line_end: Option<usize>,
    /// Or insert `new_string` after this line (0 = top of file).
    pub insert_after_line: Option<usize>,
}

impl Replacement {
    /// Whether this hunk is addressed by line number rather than text.
    fn by_line(&self) -> bool {
        self.line_start.is_some() || self.insert_after_line.is_some()
    }

    /// Settle which anchor the hunk means. Models that fill every field send
    /// the unused line fields as `0` (`line_start: 0, insert_after_line: 0`
    /// beside a real `old_string`, or `insert_after_line: 0` beside a real
    /// `line_start`), and an insertion with `line_start`/`line_end` echoing
    /// its line. Those are filler, not a second anchor; only two anchors that
    /// disagree are an error. Pinned by the model-dialects corpus test.
    fn settle_anchor(mut self) -> Result<Self, String> {
        let by_text = !self.old_string.is_empty();
        if self.line_end == Some(0) {
            self.line_end = None;
        }
        if self.insert_after_line == Some(0) && (by_text || self.line_start.is_some_and(|n| n > 0))
        {
            self.insert_after_line = None;
        }
        if self.line_start == Some(0) && (by_text || self.insert_after_line.is_some()) {
            self.line_start = None;
        }
        if let (Some(after), Some(start)) = (self.insert_after_line, self.line_start) {
            if start == after && self.line_end.is_none_or(|end| end == after) {
                self.line_start = None;
                self.line_end = None;
            } else {
                return Err(format!(
                    "`line_start` {start} replaces lines and `insert_after_line` {after} \
                     inserts after one; send only the one you mean"
                ));
            }
        }
        if by_text && self.by_line() {
            return Err(
                "anchor a hunk by `old_string` or by line number, not both; \
                 leave the unused fields out"
                    .into(),
            );
        }
        Ok(self)
    }
}

/// Arguments to `edit_file`: either one `old_string`/`new_string` pair, or a
/// batch of them in `edits`.
#[derive(Deserialize, schemars::JsonSchema)]
pub struct EditFileArgs {
    /// Path relative to the workspace root.
    pub path: String,
    /// Exact text to find, for a single replacement.
    pub old_string: Option<String>,
    /// The replacement text, for a single replacement.
    pub new_string: Option<String>,
    /// Several replacements applied together, each matched against the
    /// original file. They must not overlap.
    pub edits: Option<Vec<Replacement>>,
    /// Replace every occurrence instead of requiring a unique match.
    #[serde(default)]
    pub replace_all: bool,
}

impl EditFileArgs {
    /// Collapse the two accepted shapes into one list. Accepting both keeps
    /// the common one-line fix a one-liner while letting a rename land its six
    /// call sites in a single call instead of six round-trips.
    ///
    /// Read the model's intent, not its punctuation: models routinely fill in
    /// EVERY advertised field, leaving the unused form empty (`edits: []`
    /// beside a real pair, or a populated `edits` beside empty-string
    /// old/new). An empty form is "unused", never an error — the only real
    /// error is both forms carrying content, because then the ordering of the
    /// combined work is a guess. Pinned by the model-dialects corpus test.
    pub fn replacements(self) -> Result<Vec<Replacement>, ToolError> {
        let edits = self.edits.unwrap_or_default();
        // A lone `old_string` is a half-sent pair; say which half, or the
        // model just resends the same call.
        if edits.is_empty() && self.new_string.is_none() {
            if let Some(old) = &self.old_string {
                if !old.is_empty() {
                    return Err(ToolError::InvalidArguments(
                        "`new_string` is missing: send the replacement text as `new_string` \
                         alongside `old_string` (an empty `new_string` deletes the match)"
                            .into(),
                    ));
                }
            }
        }
        let pair = match (self.old_string, self.new_string) {
            // A both-empty pair is the unused half of the schema, not a
            // request to replace nothing with nothing.
            (Some(old), Some(new)) if !(old.is_empty() && new.is_empty()) => Some(Replacement {
                old_string: old,
                new_string: new,
                replace_all: self.replace_all,
                line_start: None,
                line_end: None,
                insert_after_line: None,
            }),
            _ => None,
        };
        match (edits.is_empty(), pair) {
            (false, None) => {
                let many = edits.len() > 1;
                edits
                    .into_iter()
                    .enumerate()
                    .map(|(i, edit)| {
                        edit.settle_anchor().map_err(|msg| {
                            ToolError::InvalidArguments(if many {
                                format!("edit {}: {msg}", i + 1)
                            } else {
                                msg
                            })
                        })
                    })
                    .collect()
            }
            (true, Some(pair)) => Ok(vec![pair]),
            (false, Some(_)) => Err(ToolError::InvalidArguments(
                "both `edits` and the `old_string`/`new_string` pair carry content — put every \
                 change in `edits` (or send only the single pair)"
                    .into(),
            )),
            (true, None) => Err(ToolError::InvalidArguments(
                "`edit_file` needs either `edits` or both `old_string` and `new_string`".into(),
            )),
        }
    }
}

#[async_trait]
impl TypedTool for EditFileTool {
    const NAME: &'static str = EDIT_FILE_TOOL;
    type Args = EditFileArgs;

    fn concurrency(&self) -> crate::Concurrency {
        crate::Concurrency::Exclusive
    }

    fn description(&self) -> &str {
        "Replace exact text in a file you have already read. One change: pass \
         `old_string` + `new_string`. Several changes to the same file: pass `edits` \
         (each matched against the original, non-overlapping, applied together or not \
         at all) — one call beats one call per change. Each `old_string` must match \
         exactly once unless `replace_all` is set, and must be the real file content: \
         do NOT include the line-number/tab prefix `read_file` adds. For bigger \
         rewrites, an entry in `edits` may address lines by number instead \
         (`line_start`/`line_end`, or `insert_after_line`) so you never retype the old \
         text; the result echoes what those lines were, so check it landed where you \
         meant."
    }

    async fn run(&self, args: EditFileArgs, _call: &CallContext) -> Result<String, ToolError> {
        let path = self.workspace.resolve(&args.path)?;
        let display = args.path.clone();
        let edits = args.replacements()?;

        // Held for the whole read-modify-write: two fleet lanes editing one
        // file queue up instead of both writing over the same original.
        let _guard = self.state.lock(&path).await?;
        let raw = tokio::fs::read_to_string(&path)
            .await
            .map_err(|e| ToolError::Execution(format!("read {}: {e}", path.display())))?;

        // Match against LF text so an `old_string` copied out of a read still
        // matches in a CRLF file; the file's own endings are restored on write.
        let (body, endings) = LineEndings::split(&raw);
        if let Err(mut err) = self.state.guard(&display, &path, &raw) {
            // On stale or unread files disclose no content, even in a diagnostic.
            if let (ToolError::InvalidArguments(message), Some(edit)) = (&mut err, edits.first()) {
                if let Some((first, last)) = read_anchor(&body, edit) {
                    message.push_str(&read_hint(first, last));
                }
            }
            return Err(err);
        }
        let outcome = apply_edits(&body, &edits)?;
        // An outlined read hides function bodies. Editing into one is editing
        // code nobody looked at — the exact mistake the outline saves tokens
        // by risking, so it's caught here rather than written.
        for &(first, last) in &outcome.touched_lines {
            if let Some((from, to)) = self.state.unseen_around(&path, first, last) {
                let mut message = format!(
                    "lines {from}-{to} of {display} were elided in your read.{}",
                    read_hint(from, to)
                );
                // A preview is diagnostic only. It never grants write access.
                let count = (to - from + 1).min(ECHO_LINES);
                for (i, line) in body.lines().skip(from - 1).take(count).enumerate() {
                    message.push_str(&format!(
                        "\n{}\t{}",
                        from + i,
                        harness_core::text::ellipsize(line, 120)
                    ));
                }
                return Err(ToolError::InvalidArguments(message));
            }
        }
        let updated = endings.restore(&outcome.text);

        tokio::fs::write(&path, &updated)
            .await
            .map_err(|e| ToolError::Execution(format!("write {}: {e}", path.display())))?;
        // Re-anchor on what's now on disk, so a follow-up edit this turn is
        // measured against the model's own change rather than the stale read —
        // carrying the seen-ranges across into the new line numbering, rather
        // than granting sight of the whole file.
        let seen = state::remap_seen(&self.state.seen_ranges(&path), &outcome.applied);
        self.state.record_parts(
            &path,
            state::fingerprint(updated.as_bytes()),
            updated.lines().count(),
            seen,
        );
        let mut result = format!("edited {} ({})", path.display(), outcome.summary);
        result.push_str(&outcome.preview);
        // A patch that drops a brace is the most common way an edit goes
        // wrong, and nothing else notices until a build runs.
        if let Some(note) = syntax::regression_note(&path, Some(&body), &outcome.text) {
            result.push_str(&format!("\n{note}"));
        }
        result.push_str(&self.state.take_rules_for(&self.relative(&path)));
        Ok(result)
    }
}

fn read_anchor(body: &str, edit: &Replacement) -> Option<(usize, usize)> {
    if edit.by_line() {
        let first = edit.line_start.or(edit.insert_after_line)?.max(1);
        return Some((first, edit.line_end.unwrap_or(first)));
    }
    if edit.old_string.is_empty() {
        return None;
    }
    let mut matches = body.match_indices(&edit.old_string);
    let (start, _) = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let first = body[..start].bytes().filter(|b| *b == b'\n').count() + 1;
    Some((first, first + edit.old_string.lines().count() - 1))
}

fn read_hint(first: usize, last: usize) -> String {
    let offset = first.saturating_sub(2).max(1);
    let limit = last
        .saturating_sub(offset)
        .saturating_add(3)
        .min(super::DEFAULT_READ_LIMIT);
    format!(" Use `read_file` offset={offset} limit={limit} before retrying.")
}

/// The line endings and BOM a file arrived with, so an edit doesn't silently
/// rewrite every line of a CRLF file (and blow up the diff its author reads).
struct LineEndings {
    crlf: bool,
    bom: bool,
}

impl LineEndings {
    fn split(raw: &str) -> (String, Self) {
        let bom = raw.starts_with('\u{feff}');
        let body = raw.strip_prefix('\u{feff}').unwrap_or(raw);
        let crlf = body.contains("\r\n");
        let normalized = if crlf {
            body.replace("\r\n", "\n")
        } else {
            body.to_string()
        };
        (normalized, Self { crlf, bom })
    }

    fn restore(&self, text: &str) -> String {
        let body = if self.crlf {
            text.replace('\n', "\r\n")
        } else {
            text.to_string()
        };
        if self.bom {
            format!("\u{feff}{body}")
        } else {
            body
        }
    }
}

/// What an applied batch produced.
struct EditOutcome {
    text: String,
    summary: String,
    /// 1-based inclusive line ranges of the original each hunk needs the
    /// model to have seen (what it replaced, or the line it inserted after),
    /// for checking them against what it was actually shown.
    touched_lines: Vec<(usize, usize)>,
    /// The same hunks with their replacement sizes, for moving the recorded
    /// seen-ranges into the edited file's coordinates.
    applied: Vec<state::AppliedEdit>,
    preview: String,
}

/// The most of a replaced range echoed back per hunk.
const ECHO_LINES: usize = 3;

/// Byte offsets where each line starts, plus one past the end, so line `i`
/// (1-based) spans `offsets[i-1]..offsets[i]`.
fn line_offsets(text: &str) -> Vec<usize> {
    let mut offsets = vec![0];
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' && i + 1 < text.len() {
            offsets.push(i + 1);
        }
    }
    if text.is_empty() {
        offsets.clear();
    }
    offsets.push(text.len());
    offsets
}

/// A line-addressed hunk resolved to `original`'s coordinates.
struct LineHunk {
    /// Byte span replaced; zero-width for an insertion.
    start: usize,
    end: usize,
    text: String,
    note: String,
    /// Lines the hunk adds, for moving seen-ranges (an insertion's leading
    /// newline that terminates an unterminated last line is not a line).
    new_lines: usize,
}

/// Resolve a line-addressed hunk to a byte span of `original` and the text
/// that goes there. An insertion is a zero-width span at the start of the
/// following line (or the end of the file), never a rewrite of a neighbour
/// the model did not ask to touch — so it needs no sight of that neighbour
/// and never collides with an edit that does replace it.
fn line_hunk(
    original: &str,
    offsets: &[usize],
    edit: &Replacement,
    label: &dyn Fn(String) -> ToolError,
) -> Result<LineHunk, ToolError> {
    let line_count = offsets.len().saturating_sub(1);
    let ensure_newline = |text: &str| {
        if text.is_empty() || text.ends_with('\n') {
            text.to_string()
        } else {
            format!("{text}\n")
        }
    };
    if let Some(after) = edit.insert_after_line {
        if edit.new_string.is_empty() {
            return Err(label(
                "`insert_after_line` needs a non-empty `new_string`".into(),
            ));
        }
        if after > line_count {
            return Err(label(format!(
                "`insert_after_line` {after} is past the end; the file has {line_count} lines"
            )));
        }
        let inserted = ensure_newline(&edit.new_string);
        let new_lines = inserted.lines().count();
        let (at, text) = if after == line_count {
            let lead = if original.is_empty() || original.ends_with('\n') {
                ""
            } else {
                "\n"
            };
            (original.len(), format!("{lead}{inserted}"))
        } else {
            (offsets[after], inserted)
        };
        return Ok(LineHunk {
            start: at,
            end: at,
            text,
            note: format!("inserted after line {after}"),
            new_lines,
        });
    }
    let first = edit.line_start.ok_or_else(|| {
        label("line-addressed edits require `line_start` or `insert_after_line`".into())
    })?;
    let last = edit.line_end.unwrap_or(first);
    if first == 0 {
        return Err(label("`line_start` is 1-based; the first line is 1".into()));
    }
    if last < first {
        return Err(label(format!(
            "`line_end` {last} is before `line_start` {first}"
        )));
    }
    if last > line_count {
        return Err(label(format!(
            "lines {first}-{last} are past the end; the file has {line_count} lines"
        )));
    }
    let (start, end) = (offsets[first - 1], offsets[last]);
    let removed = &original[start..end];
    let replacement = if edit.new_string.is_empty() {
        String::new()
    } else if removed.ends_with('\n') {
        ensure_newline(&edit.new_string)
    } else {
        edit.new_string.trim_end_matches('\n').to_string()
    };
    let was: Vec<_> = removed
        .lines()
        .take(ECHO_LINES)
        .map(|line| harness_core::text::ellipsize(line, 100))
        .collect();
    let more = removed.lines().count().saturating_sub(ECHO_LINES);
    let echo = if more > 0 {
        format!("{} … (+{more} more)", was.join(" ⏎ "))
    } else {
        was.join(" ⏎ ")
    };
    let what = if edit.new_string.is_empty() {
        "deleted"
    } else {
        "replaced"
    };
    let range = if first == last {
        format!("line {first}")
    } else {
        format!("lines {first}-{last}")
    };
    let new_lines = replacement.lines().count();
    Ok(LineHunk {
        start,
        end,
        text: replacement,
        note: format!("{what} {range} (was: {echo})"),
        new_lines,
    })
}

/// Zero-width insertions return an empty line range. Searching byte
/// offsets works even when the last character spans several bytes.
fn line_span(offsets: &[usize], start: usize, end: usize) -> (usize, usize) {
    (
        offsets.partition_point(|&i| i <= start),
        offsets.partition_point(|&i| i < end),
    )
}

/// One resolved hunk over the original text, ready to splice.
struct Span<'a> {
    start: usize,
    end: usize,
    text: &'a str,
    /// Context anchors participate in validation but never in the patch.
    context_only: bool,
    /// Index into the caller's `edits`, for error messages.
    idx: usize,
    /// Inclusive original lines. An insertion after N covers N+1 through N.
    first: usize,
    last: usize,
}

impl Span<'_> {
    fn touched(&self) -> Option<(usize, usize)> {
        if self.start == self.end {
            // An insertion only needs sight of the anchor, never its neighbour.
            (self.last > 0).then_some((self.last, self.last))
        } else {
            Some((self.first, self.last))
        }
    }
}

const PREVIEW_BYTES: usize = 1_200;

fn preview_lines(out: &mut String, sign: char, first: usize, block: &str) {
    for (i, line) in block.lines().enumerate() {
        if out.len() > PREVIEW_BYTES {
            break;
        }
        // A minified line should leave space for both sides of the edit.
        let line = harness_core::text::ellipsize(line, 120);
        out.push_str(&format!("\n{sign}{}\t{line}", first + i));
    }
}

/// Stitch disjoint matches in one forward pass. Group changes to the same
/// line so the preview and the read guard both use the actual final text.
fn stitch(
    original: &str,
    offsets: &[usize],
    spans: &[Span<'_>],
    preview: &mut String,
) -> (String, Vec<state::AppliedEdit>) {
    let mut text = String::with_capacity(original.len());
    let mut applied = Vec::new();
    let mut cursor = 0;
    let mut delta = 0isize;
    let mut edits = spans.iter().peekable();
    while let Some(mut span) = edits.next() {
        let first = span.first;
        let start = offsets[first - 1];
        text.push_str(&original[cursor..start]);
        cursor = start;
        let new_start = text.len();
        let last = loop {
            text.push_str(&original[cursor..span.start]);
            text.push_str(span.text);
            cursor = span.end;
            let Some(next) = edits.next_if(|next| next.start < offsets[span.last]) else {
                break span.last;
            };
            span = next;
        };
        let end = offsets[last];
        text.push_str(&original[cursor..end]);
        cursor = end;

        let mut new = &text[new_start..];
        // Appending to an unterminated file closes the previous line first.
        if first > last && new_start > 0 && !text[..new_start].ends_with('\n') {
            new = new.strip_prefix('\n').unwrap_or(new);
        }
        let mut new_lines = new.lines().count();
        if end < original.len() && !new.is_empty() && !new.ends_with('\n') {
            // A removed newline joins the next line. Its visibility must
            // follow that neighbour, which the model may never have read.
            new_lines -= 1;
        }
        preview_lines(preview, '-', first, &original[start..end]);
        preview_lines(preview, '+', first.saturating_add_signed(delta), new);
        applied.push(state::AppliedEdit {
            first_line: first,
            last_line: last,
            new_lines,
        });
        delta += new_lines as isize - (last + 1 - first) as isize;
    }
    text.push_str(&original[cursor..]);
    if preview.len() > PREVIEW_BYTES {
        preview.truncate(preview.floor_char_boundary(PREVIEW_BYTES));
        preview.push_str("\n… [edit preview truncated]");
    }
    (text, applied)
}

/// Apply every replacement against the *original* text, atomically: each match
/// is resolved before anything is written, so a batch with one bad hunk leaves
/// the file untouched rather than half-edited.
fn apply_edits(original: &str, edits: &[Replacement]) -> Result<EditOutcome, ToolError> {
    let many = edits.len() > 1;
    let mut spans: Vec<Span<'_>> = Vec::new();
    let mut unchanged = 0;
    let mut replaced_lines = 0usize;
    let mut inserted_lines = 0usize;

    let offsets = line_offsets(original);
    let mut preview = String::new();
    // Line-addressed hunks, resolved up front; their replacement text lives
    // here so the spans can borrow it like they borrow `edit.new_string`.
    let mut line_hunks: Vec<(LineHunk, usize)> = Vec::new();
    for (i, edit) in edits.iter().enumerate() {
        let label = |msg: String| {
            if many {
                ToolError::InvalidArguments(format!("edit {}: {msg}", i + 1))
            } else {
                ToolError::InvalidArguments(msg)
            }
        };
        if edit.by_line() {
            let hunk = line_hunk(original, &offsets, edit, &label)?;
            replaced_lines += original[hunk.start..hunk.end].lines().count();
            inserted_lines += hunk.new_lines;
            line_hunks.push((hunk, i));
            continue;
        }
        if edit.old_string.is_empty() {
            return Err(label("`old_string` is empty; nothing to match".into()));
        }
        let context_only = edit.old_string == edit.new_string;
        if context_only {
            unchanged += 1;
            if unchanged == edits.len() {
                return Err(ToolError::InvalidArguments(
                    "`old_string` and `new_string` are identical; the edit would do nothing".into(),
                ));
            }
        }
        let hits: Vec<usize> = original
            .match_indices(&edit.old_string)
            .map(|(at, _)| at)
            .collect();
        match hits.len() {
            0 => {
                return Err(label(edit_diagnostics::diagnose_no_match(
                    original,
                    &edit.old_string,
                )))
            }
            1 => {}
            _ if edit.replace_all => {}
            n => {
                let mut lines = Vec::new();
                for &start in &hits {
                    let line = offsets.partition_point(|&i| i <= start);
                    if lines.last() != Some(&line) {
                        lines.push(line);
                        if lines.len() > 5 {
                            break;
                        }
                    }
                }
                let mut locations = lines
                    .iter()
                    .take(5)
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                if lines.len() > 5 {
                    locations.push_str(", …");
                }
                return Err(label(format!(
                    "`old_string` matches {n} times on lines {locations}. Read those lines and add \
                     unique context, or use replace_all=true to change every match."
                )));
            }
        }
        if !context_only {
            replaced_lines += hits.len() * edit.old_string.lines().count();
            inserted_lines += hits.len() * edit.new_string.lines().count();
        }
        for at in hits {
            let end = at + edit.old_string.len();
            let (first_line, last_line) = line_span(&offsets, at, end);
            spans.push(Span {
                start: at,
                end,
                text: &edit.new_string,
                context_only,
                idx: i,
                first: first_line,
                last: last_line,
            });
        }
    }

    for (hunk, i) in &line_hunks {
        if preview.len() < PREVIEW_BYTES {
            preview.push('\n');
            preview.push_str(&hunk.note);
        }
        let (first, last) = line_span(&offsets, hunk.start, hunk.end);
        spans.push(Span {
            start: hunk.start,
            end: hunk.end,
            text: &hunk.text,
            context_only: false,
            idx: *i,
            first,
            last,
        });
    }

    // Overlapping hunks are the classic way a batch corrupts a file: two edits
    // both "succeed" and the second one's context is already gone. A
    // zero-width insertion at a boundary is disjoint from a replacement that
    // starts (or ends) there; two insertions at the same point are not,
    // since their order in the file would be a guess.
    spans.sort_by_key(|span| (span.start, span.end));
    for pair in spans.windows(2) {
        let (first, second) = (&pair[0], &pair[1]);
        let same_insertion_point =
            first.start == first.end && second.start == second.end && first.start == second.start;
        if second.start < first.end || same_insertion_point {
            return Err(ToolError::InvalidArguments(format!(
                "edits {} and {} overlap in the file; merge them into one edit",
                first.idx + 1,
                second.idx + 1
            )));
        }
    }

    // One guard lookup per contiguous region, even for a dense replace_all.
    let touched_lines = state::coalesce(spans.iter().filter_map(Span::touched).collect());
    // Literal context still has to match, be disjoint and have been read.
    // Only the actual changes belong in the preview and line remapping.
    if unchanged > 0 {
        spans.retain(|span| !span.context_only);
    }
    let (text, applied) = stitch(original, &offsets, &spans, &mut preview);
    let summary = if unchanged > 0 {
        format!("{} changed, {unchanged} unchanged", edits.len() - unchanged)
    } else if many {
        format!(
            "{} edits, {replaced_lines} lines replaced by {inserted_lines}",
            edits.len()
        )
    } else if spans.len() > 1 {
        format!("{} replacements", spans.len())
    } else {
        "1 replacement".to_string()
    };
    Ok(EditOutcome {
        text,
        summary,
        touched_lines,
        applied,
        preview,
    })
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::fs::testkit::*;
    use crate::{ToolError, TypedTool};

    #[tokio::test]
    async fn edit_feedback_shows_numbered_changes_without_unrelated_lines() {
        let (_dir, ws) = workspace();
        write(
            &ws,
            "f.txt",
            "UNTOUCHED_START\nlet mode = slow;\nunchanged\nsleep();\n",
        )
        .await;
        let result = EditFileTool::new(ws)
            .invoke(serde_json::json!({"path":"f.txt","edits":[
                {"old_string":"sleep();", "new_string":""},
                {"old_string":"slow", "new_string":"fast"}
            ]}))
            .await
            .unwrap();
        assert!(
            result.contains("-2\tlet mode = slow;\n+2\tlet mode = fast;"),
            "{result}"
        );
        assert!(result.contains("-4\tsleep();"), "{result}");
        assert!(!result.contains("UNTOUCHED_START") && !result.contains("unchanged"));
    }

    #[tokio::test]
    async fn preview_groups_same_line_edits_and_numbers_after_insertions() {
        let (_dir, ws) = workspace();
        write(&ws, "f.txt", "one two\nlast\n").await;
        let result = EditFileTool::new(ws)
            .invoke(serde_json::json!({"path":"f.txt","edits":[
                {"old_string":"one", "new_string":"first"},
                {"old_string":"two", "new_string":"second"},
                {"insert_after_line":0,"new_string":"intro"}
            ]}))
            .await
            .unwrap();
        assert!(
            result.contains("+1\tintro\n-1\tone two\n+2\tfirst second"),
            "{result}"
        );
        assert_eq!(result.matches("first second").count(), 1);
    }

    #[tokio::test]
    async fn edit_feedback_has_one_limit_for_the_whole_batch() {
        let (_dir, ws) = workspace();
        write(&ws, "f.txt", &"cat\n".repeat(50)).await;
        let result = EditFileTool::new(ws)
            .invoke(serde_json::json!({"path":"f.txt","old_string":"cat","new_string":"🦀".repeat(200),"replace_all":true}))
            .await.unwrap();
        assert!(result.contains("preview truncated"), "{result}");
        assert!(result.len() < 1700);
        assert!(result.contains("+1\t🦀"));
    }

    #[tokio::test]
    async fn edit_replaces_unique_string() {
        let (_dir, ws) = workspace();
        write(&ws, "f.txt", "foo bar baz").await;
        EditFileTool::new(ws.clone())
            .invoke(serde_json::json!({"path": "f.txt", "old_string": "bar", "new_string": "qux"}))
            .await
            .unwrap();
        assert_eq!(read_raw(&ws, "f.txt").await, "foo qux baz");
    }

    #[tokio::test]
    async fn line_addressed_edits_replace_delete_and_insert_without_the_old_text() {
        let (_dir, ws) = workspace();
        write(&ws, "f.txt", "one\ntwo\nthree\nfour\n").await;
        let result = EditFileTool::new(ws.clone())
            .invoke(serde_json::json!({"path": "f.txt", "edits": [
                {"line_start": 2, "line_end": 3, "new_string": "TWO\nTHREE"},
                {"line_start": 4, "new_string": ""},
                {"insert_after_line": 0, "new_string": "zero"}
            ]}))
            .await
            .unwrap();
        assert_eq!(read_raw(&ws, "f.txt").await, "zero\none\nTWO\nTHREE\n");
        assert!(
            result.contains("replaced lines 2-3 (was: two ⏎ three)"),
            "{result}"
        );
        assert!(result.contains("deleted line 4 (was: four)"), "{result}");
        assert!(result.contains("inserted after line 0"), "{result}");
    }

    #[tokio::test]
    async fn appending_after_the_last_line_and_bad_ranges() {
        let (_dir, ws) = workspace();
        write(&ws, "f.txt", "a\nb").await;
        let result = EditFileTool::new(ws.clone())
            .invoke(serde_json::json!({"path": "f.txt", "edits": [
                {"insert_after_line": 2, "new_string": "c"}
            ]}))
            .await
            .unwrap();
        assert_eq!(read_raw(&ws, "f.txt").await, "a\nb\nc\n");
        assert!(
            result.contains("+3\tc") && !result.contains("+4\t"),
            "{result}"
        );
        let err = EditFileTool::new(ws.clone())
            .invoke(serde_json::json!({"path": "f.txt", "edits": [
                {"line_start": 9, "new_string": "x"}
            ]}))
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("past the end; the file has 3 lines"),
            "{err}"
        );
        let err = EditFileTool::new(ws.clone())
            .invoke(serde_json::json!({"path": "f.txt", "edits": [
                {"line_start": 1, "old_string": "a", "new_string": "x"}
            ]}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not both"), "{err}");
    }

    #[tokio::test]
    async fn zero_filled_line_fields_apply_as_the_anchor_they_sit_beside() {
        // Models that fill every field send unused line fields as 0. Before,
        // two such replacements became two insertions at the top of the file
        // and were refused as overlapping.
        let (_dir, ws) = workspace();
        write(&ws, "f.txt", "a\nb\nc\nd\n").await;
        let zeros = |extra: serde_json::Value| {
            let mut edit = serde_json::json!(
                {"line_start": 0, "line_end": 0, "insert_after_line": 0, "old_string": "", "replace_all": false}
            );
            for (k, v) in extra.as_object().unwrap() {
                edit[k] = v.clone();
            }
            edit
        };
        EditFileTool::new(ws.clone())
            .invoke(serde_json::json!({"path": "f.txt", "old_string": "", "new_string": "", "edits": [
                zeros(serde_json::json!({"line_start": 2, "new_string": "B"})),
                zeros(serde_json::json!({"old_string": "d", "new_string": "D"})),
                zeros(serde_json::json!({"insert_after_line": 3, "line_start": 3, "line_end": 3, "new_string": "c2"})),
            ]}))
            .await
            .unwrap();
        assert_eq!(read_raw(&ws, "f.txt").await, "a\nB\nc\nc2\nD\n");
    }

    #[tokio::test]
    async fn line_addressed_edits_keep_the_freshness_and_seen_range_guards() {
        // A gated state: the file must have been read, and only shown lines
        // may be edited by number — a wrong number can't silently land in a
        // region the model never saw.
        let (_dir, ws) = workspace();
        write(&ws, "f.txt", "a\nb\nc\nd\ne\n").await;
        let state = FileState::gated();
        let tool = EditFileTool::with_state(ws.clone(), state.clone());
        let err = tool
            .invoke(serde_json::json!({"path": "f.txt", "edits": [
                {"line_start": 2, "new_string": "B"}
            ]}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("read_file"), "{err}");
        // A windowed read of lines 1-3 licenses only those.
        state.record_parts(
            &ws.resolve("f.txt").unwrap(),
            state::fingerprint(b"a\nb\nc\nd\ne\n"),
            5,
            vec![(1, 3)],
        );
        let err = tool
            .invoke(serde_json::json!({"path": "f.txt", "edits": [
                {"line_start": 5, "new_string": "E"}
            ]}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("elided in your read"), "{err}");
        tool.invoke(serde_json::json!({"path": "f.txt", "edits": [
            {"line_start": 2, "new_string": "B"}
        ]}))
        .await
        .unwrap();
        assert_eq!(read_raw(&ws, "f.txt").await, "a\nB\nc\nd\ne\n");
    }

    #[tokio::test]
    async fn windowed_reads_of_an_unchanged_file_add_up() {
        // Reading a long file a window at a time is the normal way to see the
        // parts an edit will touch. Each window must add to what was seen,
        // not replace it, or an edit spanning two windows is refused as blind
        // and the model loops re-reading. (Seen live: an HTML doc read in
        // windows by Gemini, refused edit after edit.)
        let (_dir, ws) = workspace();
        let text: String = (1..=30).map(|n| format!("line{n}\n")).collect();
        write(&ws, "f.txt", &text).await;
        let state = FileState::gated();
        let read = crate::fs::ReadFileTool::with_state(ws.clone(), state.clone());
        for (offset, limit) in [(1, 5), (20, 5)] {
            read.invoke(serde_json::json!({"path": "f.txt", "offset": offset, "limit": limit}))
                .await
                .unwrap();
        }
        let edit = EditFileTool::with_state(ws.clone(), state.clone());
        edit.invoke(serde_json::json!({"path": "f.txt", "edits": [
            {"old_string": "line2\n", "new_string": "LINE2\n"},
            {"old_string": "line22\n", "new_string": "LINE22\n"}
        ]}))
        .await
        .unwrap();
        // The gap between the windows is still unseen.
        let err = edit
            .invoke(
                serde_json::json!({"path": "f.txt", "old_string": "line10\n", "new_string": "X\n"}),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("lines 10-10"), "{err}");
    }

    #[tokio::test]
    async fn appending_after_a_fully_read_file_needs_no_sight_past_its_end() {
        // The insertion goes after line 5 of a 5-line file that was read in
        // full. The model has seen everything there is; asking it to read a
        // "line 6" that does not exist would be a dead end.
        let (_dir, ws) = workspace();
        write(&ws, "f.txt", "a\nb\nc\nd\ne\n").await;
        let state = FileState::gated();
        state.record_parts(
            &ws.resolve("f.txt").unwrap(),
            state::fingerprint(b"a\nb\nc\nd\ne\n"),
            5,
            vec![(1, 5)],
        );
        let tool = EditFileTool::with_state(ws.clone(), state.clone());
        tool.invoke(serde_json::json!({"path": "f.txt", "edits": [
            {"insert_after_line": 5, "new_string": "x"}
        ]}))
        .await
        .unwrap();
        assert_eq!(read_raw(&ws, "f.txt").await, "a\nb\nc\nd\ne\nx\n");
        // The new line counts as seen (the model wrote it), so a follow-up
        // edit there is not refused.
        tool.invoke(serde_json::json!({"path": "f.txt", "edits": [
            {"line_start": 6, "new_string": "X"}
        ]}))
        .await
        .unwrap();
        assert_eq!(read_raw(&ws, "f.txt").await, "a\nb\nc\nd\ne\nX\n");
    }

    #[tokio::test]
    async fn deleting_or_joining_lines_never_grants_sight_of_the_next_line() {
        for change in [
            serde_json::json!({"line_start":1,"new_string":""}),
            serde_json::json!({"old_string":"shown\n","new_string":""}),
            serde_json::json!({"old_string":"\n","new_string":" ","replace_all":false}),
        ] {
            let (_dir, ws) = workspace();
            let original = "shown\nhidden";
            write(&ws, "f.txt", original).await;
            let path = ws.resolve("f.txt").unwrap();
            let state = FileState::gated();
            state.record_parts(
                &path,
                state::fingerprint(original.as_bytes()),
                2,
                vec![(1, 1)],
            );
            let tool = EditFileTool::with_state(ws.clone(), state.clone());
            let result = tool
                .invoke(serde_json::json!({"path":"f.txt","edits":[change]}))
                .await
                .unwrap();
            assert!(!result.contains("hidden"), "{result}");
            let err = tool
                .invoke(serde_json::json!({"path":"f.txt","edits":[
                    {"line_start":1,"new_string":"cannot overwrite"}
                ]}))
                .await
                .unwrap_err();
            assert!(err.to_string().contains("elided in your read"), "{err}");
            assert!(state.seen_ranges(&path).is_empty());
        }
    }

    #[tokio::test]
    async fn one_long_line_leaves_preview_room_for_the_new_value() {
        let (_dir, ws) = workspace();
        let old = "🌲".repeat(500);
        write(&ws, "f.txt", &old).await;
        let result = EditFileTool::new(ws)
            .invoke(serde_json::json!({
                "path":"f.txt", "old_string":old,"new_string":"forest"
            }))
            .await
            .unwrap();
        assert!(result.contains("-1\t🌲") && result.contains("+1\tforest"));
        assert!(result.len() < 1000);
    }

    #[tokio::test]
    async fn an_insertion_only_needs_its_anchor_line_seen() {
        let (_dir, ws) = workspace();
        write(&ws, "f.txt", "a\nb\nc\nd\ne\n").await;
        let state = FileState::gated();
        // Lines 1-2 shown; line 3 (the neighbour an insertion after 2 lands
        // before) was elided. Inserting after 2 touches no line 3 text.
        state.record_parts(
            &ws.resolve("f.txt").unwrap(),
            state::fingerprint(b"a\nb\nc\nd\ne\n"),
            5,
            vec![(1, 2)],
        );
        let tool = EditFileTool::with_state(ws.clone(), state.clone());
        tool.invoke(serde_json::json!({"path": "f.txt", "edits": [
            {"insert_after_line": 2, "new_string": "x"}
        ]}))
        .await
        .unwrap();
        assert_eq!(read_raw(&ws, "f.txt").await, "a\nb\nx\nc\nd\ne\n");
        assert_eq!(state.seen_ranges(&ws.resolve("f.txt").unwrap()), [(1, 3)]);
        // But anchoring on a line the model never saw is still refused.
        let err = tool
            .invoke(serde_json::json!({"path": "f.txt", "edits": [
                {"insert_after_line": 5, "new_string": "y"}
            ]}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("elided in your read"), "{err}");
    }

    #[tokio::test]
    async fn an_insertion_batches_with_an_edit_of_the_line_it_lands_before() {
        let (_dir, ws) = workspace();
        write(&ws, "f.txt", "a\nb\nc\nd\n").await;
        let result = EditFileTool::new(ws.clone())
            .invoke(serde_json::json!({"path": "f.txt", "edits": [
                {"insert_after_line": 2, "new_string": "x"},
                {"line_start": 3, "new_string": "C"},
                {"insert_after_line": 3, "new_string": "y"}
            ]}))
            .await
            .unwrap();
        assert_eq!(
            read_raw(&ws, "f.txt").await,
            "a\nb\nx\nC\ny\nd\n",
            "{result}"
        );
        // Two insertions at the same point have no defined order.
        let err = EditFileTool::new(ws.clone())
            .invoke(serde_json::json!({"path": "f.txt", "edits": [
                {"insert_after_line": 1, "new_string": "p"},
                {"insert_after_line": 1, "new_string": "q"}
            ]}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("overlap"), "{err}");
    }

    #[tokio::test]
    async fn edit_refuses_ambiguous_match_without_replace_all() {
        let (_dir, ws) = workspace();
        let text = "private\nx x\n\nx\nx\nx\nx\nx\nx";
        write(&ws, "f.txt", text).await;
        let err = EditFileTool::new(ws.clone())
            .invoke(serde_json::json!({"path": "f.txt", "old_string": "x", "new_string": "y"}))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
        let msg = err.to_string();
        assert!(
            msg.contains("8 times") && msg.contains("lines 2, 4, 5, 6, 7, …"),
            "{msg}"
        );
        assert!(!msg.contains("private"));
        assert_eq!(
            tokio::fs::read_to_string(ws.resolve("f.txt").unwrap())
                .await
                .unwrap(),
            text
        );
    }

    #[tokio::test]
    async fn edit_rejects_noop_when_old_equals_new() {
        let (_dir, ws) = workspace();
        write(&ws, "f.txt", "hello").await;
        let err = EditFileTool::new(ws)
            .invoke(
                serde_json::json!({"path": "f.txt", "old_string": "hello", "new_string": "hello"}),
            )
            .await
            .unwrap_err();
        match err {
            ToolError::InvalidArguments(m) => assert!(m.contains("identical"), "got: {m}"),
            other => panic!("expected InvalidArguments, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn edit_diagnoses_pasted_line_number_prefix() {
        let (_dir, ws) = workspace();
        write(&ws, "f.txt", "fn main() {\n    let x = 1;\n}\n").await;
        // Model copied read_file output verbatim, prefix and all.
        let err = EditFileTool::new(ws)
            .invoke(serde_json::json!({
                "path": "f.txt",
                "old_string": "     2\t    let x = 1;",
                "new_string": "     2\t    let x = 2;"
            }))
            .await
            .unwrap_err();
        match err {
            ToolError::InvalidArguments(m) => assert!(m.contains("line-number"), "got: {m}"),
            other => panic!("expected InvalidArguments, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn edit_diagnoses_whitespace_mismatch() {
        let (_dir, ws) = workspace();
        // File is tab-indented; model matches with spaces.
        write(&ws, "f.rs", "fn f() {\n\treturn 42;\n}\n").await;
        let err = EditFileTool::new(ws)
            .invoke(serde_json::json!({
                "path": "f.rs",
                "old_string": "    return 42;",
                "new_string": "    return 43;"
            }))
            .await
            .unwrap_err();
        match err {
            ToolError::InvalidArguments(m) => assert!(m.contains("whitespace"), "got: {m}"),
            other => panic!("expected InvalidArguments, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn edit_points_at_drifted_anchor_line() {
        let (_dir, ws) = workspace();
        write(&ws, "f.rs", "let total = compute_total();\n").await;
        // The anchor line exists but the model's surrounding context is stale.
        let err = EditFileTool::new(ws)
            .invoke(serde_json::json!({
                "path": "f.rs",
                "old_string": "let total = compute_total();\nprintln!(\"{total}\");",
                "new_string": "let total = compute_total() + 1;\nprintln!(\"{total}\");"
            }))
            .await
            .unwrap_err();
        match err {
            ToolError::InvalidArguments(m) => {
                assert!(m.contains("does appear"), "got: {m}");
                assert!(m.contains("compute_total"), "got: {m}");
            }
            other => panic!("expected InvalidArguments, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn edit_plain_not_found_when_nothing_close() {
        let (_dir, ws) = workspace();
        write(&ws, "f.txt", "alpha beta gamma").await;
        let err = EditFileTool::new(ws)
            .invoke(serde_json::json!({
                "path": "f.txt",
                "old_string": "wholly unrelated content",
                "new_string": "x"
            }))
            .await
            .unwrap_err();
        match err {
            ToolError::InvalidArguments(m) => assert_eq!(m, "`old_string` not found in file"),
            other => panic!("expected InvalidArguments, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn rejected_edits_locate_the_read_without_implicitly_authorizing_it() {
        let (_dir, ws) = workspace();
        let text = "private\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\n";
        write(&ws, "notes", text).await;
        let (read, _, edit, state) = gated_tools(&ws);
        let change = serde_json::json!({"path":"notes","old_string":"h\ni","new_string":"ok"});
        let err = edit.invoke(change.clone()).await.unwrap_err().to_string();
        assert!(err.contains("offset=6 limit=6"), "{err}");
        assert!(!err.contains("private"));
        read.invoke(serde_json::json!({"path":"notes", "limit":1}))
            .await
            .unwrap();
        for _ in 0..2 {
            let err = edit.invoke(change.clone()).await.unwrap_err().to_string();
            assert!(
                err.contains("offset=6 limit=6") && err.contains("8\th"),
                "{err}"
            );
            assert!(!err.contains("private") && !err.contains("10\tj"), "{err}");
        }
        assert_eq!(state.seen_ranges(&ws.resolve("notes").unwrap()), [(1, 1)]);
        assert_eq!(read_raw(&ws, "notes").await, text);
        read.invoke(serde_json::json!({"path":"notes", "offset":6,"limit":6}))
            .await
            .unwrap();
        edit.invoke(change).await.unwrap();
    }

    #[tokio::test]
    async fn editing_into_an_elided_body_is_refused_with_the_range_to_read() {
        let (_dir, ws) = workspace();
        write(&ws, "config.rs", &long_source()).await;
        let (read, _write, edit, _state) = gated_tools(&ws);
        read.invoke(serde_json::json!({"path": "config.rs"}))
            .await
            .unwrap();

        // A line the outline hid: the model is guessing, not editing.
        let err = edit
            .invoke(serde_json::json!({
                "path": "config.rs",
                "old_string": "let step_100 = 100;",
                "new_string": "let step_100 = 999;"
            }))
            .await
            .unwrap_err();

        match err {
            ToolError::InvalidArguments(m) => {
                assert!(m.contains("elided in your read"), "got: {m}");
                assert!(m.contains("offset="), "got: {m}");
            }
            other => panic!("expected InvalidArguments, got {other:?}"),
        }

        // Reading the range makes the same edit legal.
        read.invoke(serde_json::json!({"path": "config.rs", "offset": 1, "limit": 300}))
            .await
            .unwrap();
        edit.invoke(serde_json::json!({
            "path": "config.rs",
            "old_string": "let step_100 = 100;",
            "new_string": "let step_100 = 999;"
        }))
        .await
        .unwrap();
        assert!(read_raw(&ws, "config.rs").await.contains("step_100 = 999"));
    }

    #[tokio::test]
    async fn a_windowed_read_licenses_only_the_lines_it_showed() {
        let (_dir, ws) = workspace();
        let body: String = (1..=40).map(|i| format!("let v{i} = {i};\n")).collect();
        write(&ws, "f.rs", &body).await;
        let (read, _write, edit, _state) = gated_tools(&ws);

        read.invoke(serde_json::json!({"path": "f.rs", "offset": 1, "limit": 10}))
            .await
            .unwrap();

        // Inside the window: fine.
        edit.invoke(serde_json::json!({
            "path": "f.rs", "old_string": "let v3 = 3;", "new_string": "let v3 = 33;"
        }))
        .await
        .unwrap();
        // Outside it: the model is guessing.
        let err = edit
            .invoke(serde_json::json!({
                "path": "f.rs", "old_string": "let v30 = 30;", "new_string": "let v30 = 99;"
            }))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    #[tokio::test]
    async fn editing_a_line_the_outline_showed_is_allowed() {
        let (_dir, ws) = workspace();
        write(&ws, "config.rs", &long_source()).await;
        let (read, _write, edit, _state) = gated_tools(&ws);
        read.invoke(serde_json::json!({"path": "config.rs"}))
            .await
            .unwrap();

        edit.invoke(serde_json::json!({
            "path": "config.rs",
            "old_string": "pub name: String,",
            "new_string": "pub name: Box<str>,"
        }))
        .await
        .unwrap();

        assert!(read_raw(&ws, "config.rs").await.contains("Box<str>"));
    }

    #[tokio::test]
    async fn an_edit_that_breaks_the_file_says_so_on_the_result() {
        let (_dir, ws) = workspace();
        write(&ws, "m.rs", "fn main() {\n    let x = 1;\n}\n").await;

        // Dropping the closing brace is the classic bad patch.
        let out = EditFileTool::new(ws.clone())
            .invoke(serde_json::json!({
                "path": "m.rs", "old_string": "    let x = 1;\n}", "new_string": "    let x = 1;"
            }))
            .await
            .unwrap();

        assert!(out.contains("syntax error"), "{out}");
        assert!(out.contains("edited"), "the edit still applied: {out}");
    }

    #[tokio::test]
    async fn a_clean_edit_is_not_second_guessed() {
        let (_dir, ws) = workspace();
        write(&ws, "m.rs", "fn main() {\n    let x = 1;\n}\n").await;

        let out = EditFileTool::new(ws.clone())
            .invoke(serde_json::json!({
                "path": "m.rs", "old_string": "let x = 1;", "new_string": "let x = 2;"
            }))
            .await
            .unwrap();

        assert!(!out.contains("syntax error"), "{out}");
    }

    #[tokio::test]
    async fn an_edit_ending_on_a_multibyte_character_is_applied_not_a_crash() {
        let (_dir, ws) = workspace();
        write(&ws, "f.rs", "let who = café;\nlet n = 1;\n").await;

        // The match ends mid-way through é's byte sequence; computing its line
        // span used to slice there and panic, which aborts the whole turn.
        EditFileTool::new(ws.clone())
            .invoke(serde_json::json!({
                "path": "f.rs", "old_string": "café", "new_string": "tea"
            }))
            .await
            .unwrap();

        assert_eq!(read_raw(&ws, "f.rs").await, "let who = tea;\nlet n = 1;\n");
    }

    #[tokio::test]
    async fn a_batch_of_edits_lands_in_one_call() {
        let (_dir, ws) = workspace();
        write(&ws, "f.rs", "let a = 1;\nlet b = 2;\nlet c = 3;\n").await;

        let out = EditFileTool::new(ws.clone())
            .invoke(serde_json::json!({
                "path": "f.rs",
                "edits": [
                    {"old_string": "let a = 1;", "new_string": "let a = 10;"},
                    {"old_string": "let c = 3;", "new_string": "let c = 30;"},
                ]
            }))
            .await
            .unwrap();

        assert_eq!(
            read_raw(&ws, "f.rs").await,
            "let a = 10;\nlet b = 2;\nlet c = 30;\n"
        );
        assert!(out.contains("2 edits"), "got: {out}");
    }

    #[tokio::test]
    async fn unchanged_batch_anchors_are_validated_but_never_counted_as_changes() {
        let (_dir, ws) = workspace();
        let before = "port=3\nmode=test\nmode=test\n";
        write(&ws, "config", before).await;
        let (read, _, edit, _) = gated_tools(&ws);
        let change = serde_json::json!({"old_string":"port=3", "new_string":"port=4"});
        let batch = |anchor: &str, all: bool| {
            serde_json::json!({
                "path":"config", "edits":[change,{"old_string":anchor,"new_string":anchor,"replace_all":all}]
            })
        };
        read.invoke(serde_json::json!({"path":"config","limit":1}))
            .await
            .unwrap();
        let err = edit.invoke(batch("mode=test", true)).await.unwrap_err();
        assert!(err.to_string().contains("elided"), "{err}");
        read.invoke(serde_json::json!({"path":"config"}))
            .await
            .unwrap();
        for invalid in ["missing", "mode=test", "port", ""] {
            edit.invoke(batch(invalid, false)).await.unwrap_err();
            assert_eq!(read_raw(&ws, "config").await, before);
        }
        edit.invoke(serde_json::json!({"path":"config","edits":[
            {"old_string":"port","new_string":"port"},
            {"old_string":"3","new_string":"3"}
        ]}))
        .await
        .unwrap_err();
        let out = edit.invoke(batch("mode=test", true)).await.unwrap();
        assert!(
            out.contains("1 unchanged") && !out.contains("mode=test"),
            "{out}"
        );
        assert_eq!(
            read_raw(&ws, "config").await,
            "port=4\nmode=test\nmode=test\n"
        );
    }

    #[tokio::test]
    async fn a_batch_is_all_or_nothing() {
        let (_dir, ws) = workspace();
        let before = "let a = 1;\nlet b = 2;\n";
        write(&ws, "f.rs", before).await;

        let err = EditFileTool::new(ws.clone())
            .invoke(serde_json::json!({
                "path": "f.rs",
                "edits": [
                    {"old_string": "let a = 1;", "new_string": "let a = 10;"},
                    {"old_string": "let nope = 0;", "new_string": "let nope = 1;"},
                ]
            }))
            .await
            .unwrap_err();

        match err {
            // The failing edit is named, so the model knows which one to fix.
            ToolError::InvalidArguments(m) => assert!(m.starts_with("edit 2:"), "got: {m}"),
            other => panic!("expected InvalidArguments, got {other:?}"),
        }
        // The good edit did not land — a half-applied batch is worse than none.
        assert_eq!(read_raw(&ws, "f.rs").await, before);
    }

    #[tokio::test]
    async fn overlapping_edits_are_refused() {
        let (_dir, ws) = workspace();
        write(&ws, "f.rs", "let total = compute(a, b);\n").await;

        let err = EditFileTool::new(ws.clone())
            .invoke(serde_json::json!({
                "path": "f.rs",
                "edits": [
                    {"old_string": "let total = compute(a, b);", "new_string": "let total = 0;"},
                    {"old_string": "compute(a, b)", "new_string": "compute(b, a)"},
                ]
            }))
            .await
            .unwrap_err();

        match err {
            ToolError::InvalidArguments(m) => assert!(m.contains("overlap"), "got: {m}"),
            other => panic!("expected InvalidArguments, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn edits_are_matched_against_the_original_not_each_other() {
        let (_dir, ws) = workspace();
        // A swap: applied incrementally these would chase each other's output.
        write(&ws, "f.rs", "alpha\nbeta\n").await;

        EditFileTool::new(ws.clone())
            .invoke(serde_json::json!({
                "path": "f.rs",
                "edits": [
                    {"old_string": "alpha", "new_string": "beta"},
                    {"old_string": "beta", "new_string": "alpha"},
                ]
            }))
            .await
            .unwrap();

        assert_eq!(read_raw(&ws, "f.rs").await, "beta\nalpha\n");
    }

    #[tokio::test]
    async fn a_crlf_file_keeps_its_line_endings() {
        let (_dir, ws) = workspace();
        write(&ws, "f.rs", "let a = 1;\r\nlet b = 2;\r\n").await;

        // The model's `old_string` comes from a read, which shows LF.
        EditFileTool::new(ws.clone())
            .invoke(serde_json::json!({
                "path": "f.rs", "old_string": "let a = 1;\nlet b = 2;",
                "new_string": "let a = 9;\nlet b = 8;"
            }))
            .await
            .unwrap();

        assert_eq!(read_raw(&ws, "f.rs").await, "let a = 9;\r\nlet b = 8;\r\n");
    }

    #[tokio::test]
    async fn a_byte_order_mark_survives_an_edit() {
        let (_dir, ws) = workspace();
        write(&ws, "f.txt", "\u{feff}hello world").await;

        EditFileTool::new(ws.clone())
            .invoke(serde_json::json!({
                "path": "f.txt", "old_string": "world", "new_string": "there"
            }))
            .await
            .unwrap();

        assert_eq!(read_raw(&ws, "f.txt").await, "\u{feff}hello there");
    }

    #[tokio::test]
    async fn mixing_the_single_and_batch_forms_is_rejected() {
        let (_dir, ws) = workspace();
        write(&ws, "f.rs", "x").await;

        let err = EditFileTool::new(ws)
            .invoke(serde_json::json!({
                "path": "f.rs",
                "old_string": "x",
                "new_string": "y",
                "edits": [{"old_string": "x", "new_string": "z"}]
            }))
            .await
            .unwrap_err();

        assert!(matches!(err, ToolError::InvalidArguments(_)));
    }

    #[tokio::test]
    async fn editing_a_file_the_model_never_read_is_refused() {
        let (_dir, ws) = workspace();
        write(&ws, "f.rs", "let x = 1;\n").await;
        let (_read, _write, edit, _state) = gated_tools(&ws);

        let err = edit
            .invoke(serde_json::json!({
                "path": "f.rs", "old_string": "let x = 1;", "new_string": "let x = 2;"
            }))
            .await
            .unwrap_err();

        match err {
            ToolError::InvalidArguments(m) => assert!(m.contains("read_file"), "got: {m}"),
            other => panic!("expected InvalidArguments, got {other:?}"),
        }
        // And nothing was written.
        assert_eq!(read_raw(&ws, "f.rs").await, "let x = 1;\n");
    }

    #[tokio::test]
    async fn editing_after_reading_is_allowed_and_re_anchors_for_the_next_edit() {
        let (_dir, ws) = workspace();
        write(&ws, "f.rs", "let x = 1;\nlet y = 2;\n").await;
        let (read, _write, edit, _state) = gated_tools(&ws);

        read.invoke(serde_json::json!({"path": "f.rs"}))
            .await
            .unwrap();
        edit.invoke(serde_json::json!({
            "path": "f.rs", "old_string": "let x = 1;", "new_string": "let x = 9;"
        }))
        .await
        .unwrap();
        // The model's own edit doesn't make the file "stale" for the next one.
        edit.invoke(serde_json::json!({
            "path": "f.rs", "old_string": "let y = 2;", "new_string": "let y = 8;"
        }))
        .await
        .unwrap();

        assert_eq!(read_raw(&ws, "f.rs").await, "let x = 9;\nlet y = 8;\n");
    }

    #[tokio::test]
    async fn an_edit_onto_content_that_moved_underneath_is_refused() {
        let (_dir, ws) = workspace();
        write(&ws, "f.rs", "let x = 1;\n").await;
        let (read, _write, edit, _state) = gated_tools(&ws);
        read.invoke(serde_json::json!({"path": "f.rs"}))
            .await
            .unwrap();
        // The user (or a formatter, or another lane) rewrites the file.
        tokio::fs::write(ws.resolve("f.rs").unwrap(), "let x = 1;\nlet extra = 0;\n")
            .await
            .unwrap();

        let err = edit
            .invoke(serde_json::json!({
                "path": "f.rs", "old_string": "let x = 1;", "new_string": "let x = 2;"
            }))
            .await
            .unwrap_err();

        match err {
            ToolError::InvalidArguments(m) => {
                assert!(m.contains("changed on disk"), "got: {m}");
                assert!(m.contains("1 lines then, 2 now"), "got: {m}");
            }
            other => panic!("expected InvalidArguments, got {other:?}"),
        }
        // The other party's line survives.
        assert!(read_raw(&ws, "f.rs").await.contains("let extra = 0;"));
    }

    #[tokio::test]
    async fn concurrent_edits_to_one_file_both_land() {
        let (_dir, ws) = workspace();
        write(&ws, "shared.rs", "alpha\nbeta\n").await;
        let (read, _write, edit, state) = gated_tools(&ws);
        read.invoke(serde_json::json!({"path": "shared.rs"}))
            .await
            .unwrap();

        // Two lanes, one file. Without the per-path lock these interleave and
        // the second write reverts the first.
        let one = EditFileTool::with_state(ws.clone(), state.clone());
        let two = EditFileTool::with_state(ws.clone(), state.clone());
        let (a, b) = tokio::join!(
            one.invoke(
                serde_json::json!({"path": "shared.rs", "old_string": "alpha", "new_string": "ALPHA"})
            ),
            two.invoke(
                serde_json::json!({"path": "shared.rs", "old_string": "beta", "new_string": "BETA"})
            ),
        );
        a.unwrap();
        b.unwrap();
        drop(edit);

        assert_eq!(read_raw(&ws, "shared.rs").await, "ALPHA\nBETA\n");
    }
}
