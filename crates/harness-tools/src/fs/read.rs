//! `read_file` — show the model a file.
//!
//! Line-numbered `cat -n` output, an optional window, and — for a whole-file
//! read of a large source file — a tree-sitter outline instead of every line
//! (see [`super::outline`]). Every read records what it displayed in
//! [`super::state`], which is what later lets an edit tell "you have seen
//! this" from "you are guessing".

use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;

use crate::sandbox::Workspace;
use crate::{CallContext, ToolError, TypedTool};

use super::relative_to;
use super::state::FileState;
use super::{outline, state};
use super::{DEFAULT_READ_LIMIT, MAX_LINE_LEN, MAX_READ_CHARS, READ_FILE_TOOL};

/// Read a UTF-8 text file with `cat -n`-style line numbers.
pub struct ReadFileTool {
    workspace: Workspace,
    state: Arc<FileState>,
}

impl ReadFileTool {
    /// A standalone read tool with its own (ungated) session state.
    pub fn new(workspace: Workspace) -> Self {
        Self::with_state(workspace, FileState::ungated())
    }

    /// A read tool sharing session state with the write/edit tools, so what it
    /// shows the model is what their staleness checks compare against.
    pub fn with_state(workspace: Workspace, state: Arc<FileState>) -> Self {
        Self { workspace, state }
    }

    fn relative(&self, resolved: &Path) -> std::path::PathBuf {
        relative_to(&self.workspace, resolved)
    }
}

/// Arguments to `read_file`.
#[derive(Deserialize, schemars::JsonSchema)]
pub struct ReadFileArgs {
    /// Path relative to the workspace root.
    pub path: String,
    /// 1-based line to start reading from.
    pub offset: Option<usize>,
    /// Maximum number of lines to read.
    pub limit: Option<usize>,
    /// Up to 32 line ranges, e.g. ["2-9","70","92-"]. Replaces offset/limit.
    pub ranges: Option<Vec<String>>,
    /// Exact, unique definition name instead of line selection.
    pub symbol: Option<String>,
}

impl ReadFileArgs {
    /// Some models fill every optional field. Ignore blank selectors beside
    /// another selection, but only omitted selectors imply a default read.
    pub fn normalized(mut self) -> Result<Self, ToolError> {
        if self.symbol.is_none() && self.ranges.is_none() {
            return Ok(self);
        }
        self.symbol = self.symbol.filter(|name| !name.trim().is_empty());
        self.ranges = self.ranges.filter(|ranges| !ranges.is_empty());
        let window = self.offset.is_some() || self.limit.is_some();
        if !window && self.symbol.is_none() && self.ranges.is_none() {
            return Err(ToolError::InvalidArguments(
                "empty symbol or ranges. Specify a symbol, ranges or offset/limit. \
                 Send only path for a default read."
                    .into(),
            ));
        }
        if self.symbol.is_some() && (self.ranges.is_some() || window) {
            return Err(ToolError::InvalidArguments(
                "use symbol without ranges, offset or limit".into(),
            ));
        }
        Ok(self)
    }
}

#[async_trait]
impl TypedTool for ReadFileTool {
    const NAME: &'static str = READ_FILE_TOOL;
    type Args = ReadFileArgs;

    fn description(&self) -> &str {
        "Read workspace text (number, tab, content). Large source files default to an \
         outline. Use offset/limit or batch distant sections with ranges for exact lines \
         (2000 total). Read elided lines before editing. Omit number/tab in edit_file."
    }

    async fn run(&self, args: ReadFileArgs, call: &CallContext) -> Result<String, ToolError> {
        let path = self.workspace.resolve(&args.path)?;

        let args = args.normalized()?;
        let selection = Selection::parse(&args)?;
        // A picture is shown, not dumped: the result carries an attach marker
        // the agent turns into an image part right after it, so a model that
        // can see gets the pixels and one that can't still learns the size.
        if let Some(summary) = image_summary(&path, &args.path).await {
            return Ok(summary);
        }

        let file = path.clone();
        // Leave room for the continuation and always make at least one
        // line of progress, even at the end of a small context window.
        let page = page_limit(call);
        let batch = call.read_batch.clone();
        let result = tokio::task::spawn_blocking(move || match args.symbol {
            Some(name) => read_symbol(&file, &name, page),
            None => match batch {
                Some(batch) => batch.read(&file, selection, page),
                None => read_text(&file, selection, page),
            },
        })
        .await
        .map_err(|e| ToolError::Execution(format!("read {}: {e}", path.display())))?
        .map_err(|e| ToolError::Execution(format!("read {}: {e}", path.display())))?;

        self.state
            .record_parts(&path, result.hash, result.lines, result.seen);
        Ok(result.text + &self.state.take_rules_for(&self.relative(&path)))
    }
}

fn page_limit(call: &CallContext) -> Option<usize> {
    call.page_bytes
        .map(|n| n.saturating_sub(160).min(MAX_READ_CHARS))
}

#[derive(Clone, PartialEq)]
struct Selection {
    ranges: Vec<(usize, usize)>,
    outline: bool,
    sparse: bool,
}

// Accept sed-style inclusive pairs only inside read_file. A list of
// individual lines still uses distinct array entries.
fn read_range(spec: &str) -> Option<(usize, Option<usize>)> {
    let Some((start, end)) = spec.split_once(',') else {
        return harness_core::text::parse_line_range(spec);
    };
    let positive = |n: &str| {
        let n = n.trim();
        if !n.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        n.parse::<usize>().ok().filter(|n| *n > 0)
    };
    Some((positive(start)?, Some(positive(end)?)))
}

impl Selection {
    fn parse(args: &ReadFileArgs) -> Result<Self, ToolError> {
        let Some(specs) = &args.ranges else {
            let start = args.offset.unwrap_or(1).max(1);
            let limit = args
                .limit
                .unwrap_or(DEFAULT_READ_LIMIT)
                .min(DEFAULT_READ_LIMIT);
            return Ok(Self {
                ranges: vec![(start, (start - 1).saturating_add(limit))],
                outline: args.offset.is_none() && args.limit.is_none(),
                sparse: false,
            });
        };
        if args.offset.is_some() || args.limit.is_some() || !(1..=32).contains(&specs.len()) {
            return Err(ToolError::InvalidArguments(
                "use 1-32 ranges without offset or limit".into(),
            ));
        }
        let mut ranges = Vec::with_capacity(specs.len());
        for spec in specs {
            let (start, end) = read_range(spec)
                .filter(|(start, end)| end.is_none_or(|end| *start <= end) && spec.trim() != "-")
                .ok_or_else(|| {
                    ToolError::InvalidArguments(
                        "ranges must be ascending line numbers like 4, 7-12 or 20-".into(),
                    )
                })?;
            ranges.push((start, end.unwrap_or(usize::MAX)));
        }
        Ok(Self {
            ranges: state::coalesce(ranges),
            outline: false,
            sparse: true,
        })
    }
}

#[derive(Default, Clone)]
struct FileRead {
    text: String,
    hash: u64,
    lines: usize,
    seen: Vec<(usize, usize)>,
}

fn read_symbol(path: &Path, symbol: &str, page: Option<usize>) -> std::io::Result<FileRead> {
    use std::io::Error;
    let mut source = String::new();
    std::fs::File::open(path)?
        .take(outline::MAX_OUTLINE_BYTES + 1)
        .read_to_string(&mut source)?;
    if source.len() as u64 > outline::MAX_OUTLINE_BYTES {
        return Err(Error::other("symbol lookup exceeds 2 MiB, use line ranges"));
    }
    let span = super::symbols::locate(path, &source, symbol).map_err(Error::other)?;
    read_numbered(
        source.as_bytes(),
        Selection {
            ranges: vec![span],
            outline: false,
            sparse: true,
        },
        page,
    )
}

/// Parse and render on a blocking worker. An outline that isn't worthwhile
/// falls back to numbering the same bytes, even if the file grew during IO.
fn read_text(path: &Path, selection: Selection, page: Option<usize>) -> std::io::Result<FileRead> {
    let mut file = std::fs::File::open(path)?;
    let mut prefix = Vec::new();
    if selection.outline
        && outline::language_for(path).is_some()
        && file.metadata()?.len() <= outline::MAX_OUTLINE_BYTES
    {
        file.by_ref()
            .take(outline::MAX_OUTLINE_BYTES + 1)
            .read_to_end(&mut prefix)?;
        if let Some(result) = read_outline(path, &prefix, page) {
            return Ok(result);
        }
    }
    read_numbered(prefix.as_slice().chain(file), selection, page)
}

fn read_outline(path: &Path, bytes: &[u8], page: Option<usize>) -> Option<FileRead> {
    if bytes.len() as u64 > outline::MAX_OUTLINE_BYTES {
        return None;
    }
    // Invalid UTF-8 still has a useful numbered, lossy rendering.
    let Ok(source) = std::str::from_utf8(bytes) else {
        return None;
    };
    let outline = outline::summarize(path, source)?;
    if outline.text.lines().count() > DEFAULT_READ_LIMIT
        || page.is_some_and(|cap| outline.text.len() > cap)
        || outline.text.chars().count() > MAX_READ_CHARS
    {
        return None;
    }
    Some(FileRead {
        text: format!(
            "{}… [{} of {} lines shown; bodies elided as marked]\n",
            outline.text,
            outline.total_lines - outline.elided_lines(),
            outline.total_lines
        ),
        hash: state::fingerprint(bytes),
        lines: outline.total_lines,
        seen: outline.seen,
    })
}

/// Image extensions `read_file` shows rather than reads as text.
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp", "tiff", "tif"];

/// For an image file: the attach marker plus a one-line description. `None`
/// for anything that isn't an image by extension, so text reads are
/// untouched. An unreadable or undecodable image still returns its size
/// rather than a garbled text dump.
async fn image_summary(path: &Path, display: &str) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if !IMAGE_EXTENSIONS.contains(&ext.as_str()) {
        return None;
    }
    let bytes = tokio::fs::read(path).await.ok()?;
    let size = harness_core::fmt::format_bytes(bytes.len() as u64);
    let dims = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_dimensions().ok());
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| display.to_string());
    let shape = match dims {
        Some((w, h)) => format!("{w}×{h}, {size}"),
        None => format!("{size}, dimensions unknown"),
    };
    Some(format!(
        "[image {name} — {shape}; it is attached below so you can look at it]\n{}",
        harness_core::attach::image_marker(&path.display().to_string())
    ))
}

/// Planned only after gating. A batch exists for one shared wave and
/// stores the bounded pages, never a copy of the entire file.
#[derive(Clone)]
pub struct ReadBatch {
    group: Arc<Group>,
    index: usize,
}

struct Group {
    windows: Vec<(Selection, Option<usize>)>,
    results: std::sync::OnceLock<(std::path::PathBuf, std::io::Result<Vec<FileRead>>)>,
}

impl std::fmt::Debug for ReadBatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadBatch")
            .field("index", &self.index)
            .finish_non_exhaustive()
    }
}
impl PartialEq for ReadBatch {
    fn eq(&self, other: &Self) -> bool {
        self.index == other.index && Arc::ptr_eq(&self.group, &other.group)
    }
}
impl Eq for ReadBatch {}

impl ReadBatch {
    pub fn plan<'a>(calls: impl IntoIterator<Item = (&'a serde_json::Value, &'a mut CallContext)>) {
        let mut groups = std::collections::HashMap::new();
        for (args, call) in calls {
            let Ok(args) = serde_json::from_value::<ReadFileArgs>(args.clone()) else {
                continue;
            };
            let Ok(args) = args.normalized() else {
                continue;
            };
            let Ok(selection) = Selection::parse(&args) else {
                continue;
            };
            if args.symbol.is_none() && !selection.outline {
                groups
                    .entry(args.path)
                    .or_insert_with(Vec::new)
                    .push((selection, call));
            }
        }
        for group in groups.into_values().filter(|g| g.len() > 1) {
            let (windows, calls): (Vec<_>, Vec<_>) = group
                .into_iter()
                .map(|(s, c)| ((s, page_limit(c)), c))
                .unzip();
            let group = Arc::new(Group {
                windows,
                results: std::sync::OnceLock::new(),
            });
            for (index, call) in calls.into_iter().enumerate() {
                call.read_batch = Some(Self {
                    group: group.clone(),
                    index,
                });
            }
        }
    }

    fn read(
        &self,
        path: &Path,
        selection: Selection,
        page: Option<usize>,
    ) -> std::io::Result<FileRead> {
        let (resolved, result) = self.group.results.get_or_init(|| {
            let outputs = self
                .group
                .windows
                .iter()
                .map(|(s, n)| Page::new(s, *n))
                .collect();
            (
                path.to_owned(),
                std::fs::File::open(path).and_then(|file| scan(file, outputs)),
            )
        });
        if path != resolved
            || !self
                .group
                .windows
                .get(self.index)
                .is_some_and(|(s, n)| s == &selection && *n == page)
        {
            return read_text(path, selection, page);
        }
        let pages = result
            .as_ref()
            .map_err(|e| std::io::Error::new(e.kind(), e.to_string()))?;
        pages
            .get(self.index)
            .cloned()
            .ok_or_else(|| std::io::Error::other("missing read batch result"))
    }
}

struct Page<'a> {
    selection: &'a Selection,
    ranges: &'a [(usize, usize)],
    result: FileRead,
    remaining: usize,
    byte_limit: bool,
    shown: usize,
    resume: Option<usize>,
}
impl<'a> Page<'a> {
    fn new(selection: &'a Selection, page: Option<usize>) -> Self {
        Self {
            selection,
            ranges: &selection.ranges,
            result: FileRead::default(),
            remaining: page.unwrap_or(MAX_READ_CHARS),
            byte_limit: page.is_some(),
            shown: 0,
            resume: None,
        }
    }
    fn push(&mut self, bytes: &[u8]) {
        self.result.lines += 1;
        let number = self.result.lines;
        if self.resume.is_some() {
            return;
        }
        while let Some(((_, end), rest)) = self.ranges.split_first() {
            if *end >= number {
                break;
            }
            self.ranges = rest;
        }
        if self.ranges.first().is_none_or(|(start, _)| *start > number) {
            return;
        }
        let text = String::from_utf8_lossy(bytes);
        let cut = text.char_indices().nth(MAX_LINE_LEN).map(|(i, _)| i);
        let (visible, note) = match cut {
            Some(i) => (&text[..i], "… [line truncated]"),
            None => (text.as_ref(), ""),
        };
        let rendered = format!("{number:>6}\t{visible}{note}\n");
        // A standalone read has a character limit. An agent also asks
        // for a byte budget. Let the first line through so paging advances.
        let cost = if self.byte_limit {
            rendered.len()
        } else {
            rendered.chars().count()
        };
        if self.shown >= DEFAULT_READ_LIMIT || (self.shown > 0 && cost > self.remaining) {
            self.resume = Some(number);
            return;
        }
        self.remaining = self.remaining.saturating_sub(cost);
        self.shown += 1;
        self.result.text.push_str(&rendered);
        if cut.is_none() {
            match self.result.seen.last_mut() {
                Some((_, end)) if *end == number - 1 => *end = number,
                _ => self.result.seen.push((number, number)),
            }
        }
    }
    fn finish(self, hash: u64) -> FileRead {
        let Self {
            mut result,
            resume,
            selection,
            shown,
            ..
        } = self;
        result.hash = hash;
        let total = result.lines;
        let first = selection.ranges.first().map_or(1, |r| r.0);
        if total == 0 {
            result.text = "(file is empty)".into();
        } else if first > total {
            result.text = format!(
                "(offset {first} is past the end of the file, which has {total} line{})",
                if total == 1 { "" } else { "s" }
            );
        } else if let Some(next) = resume {
            result.text.push_str(&format!("… [showing lines from {first} of {total}; output capped, continue with offset={next}]\n"));
        } else if selection.sparse {
            result
                .text
                .push_str(&format!("… [{shown} of {total} lines selected]\n"));
        } else if shown == 0 {
            result.text = format!("(no lines requested; file has {total} lines)");
        } else if first - 1 + shown < total {
            result.text.push_str(&format!(
                "… [showing lines {first}-{} of {total}; continue with offset={}]\n",
                first - 1 + shown,
                first + shown
            ));
        }
        result
    }
}

fn read_numbered(
    reader: impl Read,
    selection: Selection,
    page: Option<usize>,
) -> std::io::Result<FileRead> {
    scan(reader, vec![Page::new(&selection, page)])?
        .pop()
        .ok_or_else(|| std::io::Error::other("missing read result"))
}

/// Hash even the skipped lines to detect edits anywhere in the file.
fn scan(mut reader: impl Read, mut outputs: Vec<Page<'_>>) -> std::io::Result<Vec<FileRead>> {
    let mut line = Vec::new();
    let mut hasher = state::StreamingFingerprint::default();
    let mut chunk = [0u8; 32768];
    loop {
        let n = reader.read(&mut chunk)?;
        hasher.update(&chunk[..n]);
        for part in chunk[..n].split_inclusive(|b| *b == b'\n') {
            let bytes = part.strip_suffix(b"\n").unwrap_or(part);
            let space = (MAX_LINE_LEN * 4 + 1).saturating_sub(line.len());
            line.extend_from_slice(&bytes[..space.min(bytes.len())]);
            if bytes.len() == part.len() {
                continue;
            }
            for output in &mut outputs {
                output.push(&line);
            }
            line.clear();
        }
        if n == 0 {
            if !line.is_empty() {
                for output in &mut outputs {
                    output.push(&line);
                }
            }
            break;
        }
    }
    let hash = hasher.finish();
    Ok(outputs.into_iter().map(|p| p.finish(hash)).collect())
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::fs::testkit::*;
    use crate::fs::PathRule;
    use crate::{ToolError, TypedTool};

    #[tokio::test]
    async fn empty_selectors_preserve_the_chosen_read_and_its_edit_coverage() {
        let (_dir, ws) = workspace();
        write(
            &ws,
            "lib.rs",
            "fn before() {}\nfn target() {}\nfn after() {}\n",
        )
        .await;
        for args in [
            serde_json::json!({"path":"lib.rs","symbol":"target","ranges":[]}),
            serde_json::json!({"path":"lib.rs","symbol":"  ","ranges":["2"]}),
            serde_json::json!({"path":"lib.rs","symbol":"","offset":2,"limit":1}),
            serde_json::json!({"path":"lib.rs","ranges":[],"offset":2,"limit":1}),
        ] {
            let (read, _, _, state) = gated_tools(&ws);
            let out = read.invoke(args).await.unwrap();
            assert!(out.contains("fn target()"), "{out}");
            assert!(
                !out.contains("fn before()") && !out.contains("fn after()"),
                "{out}"
            );
            assert_eq!(state.seen_ranges(&ws.resolve("lib.rs").unwrap()), [(2, 2)]);
        }
    }

    #[test]
    fn batch_planning_accepts_windows_with_unused_selectors() {
        let a = serde_json::json!({"path":"f","offset":2,"ranges":[],"symbol":""});
        let b = serde_json::json!({"path":"f","limit":1,"ranges":[],"symbol":""});
        let mut first = CallContext::default();
        let mut second = CallContext::default();
        ReadBatch::plan([(&a, &mut first), (&b, &mut second)]);
        assert!(first.read_batch.is_some() && second.read_batch.is_some());
    }

    #[tokio::test]
    async fn empty_or_conflicting_selectors_do_not_authorize_a_read() {
        let (_dir, ws) = workspace();
        write(&ws, "lib.rs", "fn target() {}\n").await;
        let (read, _, _, state) = gated_tools(&ws);
        for args in [
            serde_json::json!({"path":"lib.rs","symbol":" "}),
            serde_json::json!({"path":"lib.rs","symbol":"","ranges":[]}),
        ] {
            let err = read.invoke(args).await.unwrap_err();
            assert!(err.to_string().contains("Send only path"), "{err}");
        }
        for args in [
            serde_json::json!({"path":"lib.rs","symbol":"target","ranges":["1"]}),
            serde_json::json!({"path":"lib.rs","symbol":"target","ranges":[],"offset":1}),
            serde_json::json!({"path":"lib.rs","symbol":"","ranges":["1"],"limit":1}),
            serde_json::json!({"path":"lib.rs","symbol":"","ranges":[""],"limit":1}),
        ] {
            let err = read.invoke(args).await.unwrap_err();
            assert!(matches!(err, ToolError::InvalidArguments(_)), "{err}");
        }
        assert!(state.tracked_paths().is_empty());
    }

    #[tokio::test]
    async fn gated_sibling_windows_use_one_snapshot_then_expire() {
        let (_dir, ws) = workspace();
        let (read, _, _, state) = gated_tools(&ws);
        write(&ws, "f", "one\ntwo\nthree\n").await;
        let a = serde_json::json!({"path":"f","offset":1,"limit":1});
        let b = serde_json::json!({"path":"f","offset":3,"limit":1});
        let mut first = CallContext::default();
        let mut second = CallContext::default();
        ReadBatch::plan([(&a, &mut first), (&b, &mut second)]);
        assert!(read.invoke_from(a, &first).await.unwrap().contains("one"));
        write(&ws, "f", "one\ntwo\nnew\n").await;
        let third = read.invoke_from(b.clone(), &second).await.unwrap();
        assert!(third.contains("three") && !third.contains("two"));
        let path = ws.resolve("f").unwrap();
        assert_eq!(state.seen_ranges(&path), [(1, 1), (3, 3)]);
        assert!(matches!(
            state.verify(&path, "one\ntwo\nnew\n"),
            super::super::Freshness::Changed { .. }
        ));
        assert!(read.invoke(b).await.unwrap().contains("new"));
    }

    #[tokio::test]
    async fn symbol_read_only_authorizes_the_matching_definition() {
        let (_dir, ws) = workspace();
        write(
            &ws,
            "code.rs",
            "fn before() {}\nfn target() {\n    before();\n}\nfn after() {}\n",
        )
        .await;
        let (read, _, _, state) = gated_tools(&ws);
        let out = read
            .invoke(serde_json::json!({"path":"code.rs","symbol":"target"}))
            .await
            .unwrap();
        assert!(out.contains("3\t    before();"), "{out}");
        assert_eq!(state.seen_ranges(&ws.resolve("code.rs").unwrap()), [(2, 4)]);
        for args in [
            serde_json::json!({"path":"code.rs","symbol":"target","limit":2}),
            serde_json::json!({"path":"code.rs","symbol":"missing"}),
        ] {
            assert!(read.invoke(args).await.is_err());
        }
        write(
            &ws,
            "code.py",
            "class A:\n def save(self): pass\nclass B:\n def save(self): pass\n",
        )
        .await;
        let err = read
            .invoke(serde_json::json!({"path":"code.py","symbol":"save"}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("multiple"), "{err}");
    }

    #[tokio::test]
    async fn sparse_reads_merge_overlaps_and_only_unlock_the_lines_shown() {
        let (_dir, ws) = workspace();
        write(&ws, "f.rs", &long_source()).await;
        let (read, _, edit, state) = gated_tools(&ws);
        let out = read
            .invoke(serde_json::json!({
                "path":"f.rs", "ranges":["106,108", "6", "105-107", "109"]
            }))
            .await
            .unwrap();
        assert_eq!(
            state.seen_ranges(&ws.resolve("f.rs").unwrap()),
            [(6, 6), (105, 109)]
        );
        assert_eq!(out.matches("let step_100 = 100;").count(), 1);
        assert!(out.starts_with("     6\t"), "{out}");
        assert!(!out.contains("step_50"));
        let change = |i| {
            serde_json::json!({
                "path":"f.rs", "old_string":format!("let step_{i} = {i};"), "new_string":"let answer = 42;"
            })
        };
        let err = edit.invoke(change(50)).await.unwrap_err();
        assert!(err.to_string().contains("read_file"), "{err}");
        edit.invoke(change(100)).await.unwrap();
    }

    #[tokio::test]
    async fn invalid_selections_do_not_fall_back_to_a_full_read() {
        let (_dir, ws) = workspace();
        write(&ws, "a.txt", "private\n").await;
        let (read, _, _, state) = gated_tools(&ws);
        for args in [
            serde_json::json!({"path":"a.txt","ranges":[]}),
            serde_json::json!({"path":"a.txt","ranges":["4,2"]}),
            serde_json::json!({"path":"a.txt","ranges":["0,1"]}),
            serde_json::json!({"path":"a.txt","ranges":["1,2,3"]}),
            serde_json::json!({"path":"a.txt","ranges":["1,2-3"]}),
            serde_json::json!({"path":"a.txt","ranges":["1,"]}),
            serde_json::json!({"path":"a.txt","ranges":[",3"]}),
            serde_json::json!({"path":"a.txt","ranges":["+1,2"]}),
            serde_json::json!({"path":"a.txt","ranges":["5-3"]}),
            serde_json::json!({"path":"a.txt","ranges":["oops"]}),
            serde_json::json!({"path":"a.txt","ranges":["2-"],"offset":1}),
            serde_json::json!({"path":"a.txt","ranges":["2"],"limit":3}),
        ] {
            let err = read.invoke(args).await.unwrap_err();
            assert!(err.to_string().contains("ranges"), "{err}");
        }
        assert!(state.tracked_paths().is_empty());
    }

    #[tokio::test]
    async fn sparse_reads_bound_total_output_and_report_the_real_continuation() {
        let (_dir, ws) = workspace();
        let body = format!("{}\n", "🦀".repeat(1000)).repeat(110);
        write(&ws, "a.txt", &body).await;
        let (read, _, _, state) = gated_tools(&ws);
        let out = read
            .invoke(serde_json::json!({"path":"a.txt", "ranges":["1", "10-"]}))
            .await
            .unwrap();
        let path = ws.resolve("a.txt").unwrap();
        let last = state.seen_ranges(&path).last().unwrap().1;
        assert!(last < 110);
        assert!(
            out.contains(&format!("offset={}", last + 1)),
            "{}",
            out.lines().last().unwrap()
        );
        assert_eq!(state.verify(&path, &body), crate::Freshness::Fresh);
        assert!(state.unseen_around(&path, 2, 9).is_some());
        assert!(state.unseen_around(&path, last + 1, last + 1).is_some());
    }

    #[tokio::test]
    async fn three_distant_settings_cost_less_than_a_tenth_of_a_contiguous_read() {
        let (_dir, ws) = workspace();
        let body = (1..=1000)
            .map(|n| format!("setting.{n} = value-{n}\n"))
            .collect::<String>();
        write(&ws, "settings.txt", &body).await;
        let read = ReadFileTool::new(ws);
        let all = read
            .invoke(serde_json::json!({"path":"settings.txt"}))
            .await
            .unwrap();
        let selected = read
            .invoke(serde_json::json!({
                "path":"settings.txt","ranges":["10-14","411-415","990-994"]
            }))
            .await
            .unwrap();
        for n in [10, 14, 411, 415, 990, 994] {
            assert!(selected.contains(&format!("{n:>6}\tsetting.{n} = value-{n}\n")));
        }
        assert!(
            selected.len() * 10 < all.len(),
            "{} vs {}",
            selected.len(),
            all.len()
        );
    }

    #[tokio::test]
    async fn read_returns_numbered_lines() {
        let (_dir, ws) = workspace();
        write(&ws, "a.txt", "first\nsecond\n").await;
        let out = ReadFileTool::new(ws)
            .invoke(serde_json::json!({"path": "a.txt"}))
            .await
            .unwrap();
        assert_eq!(out, "     1\tfirst\n     2\tsecond\n");
    }

    #[tokio::test]
    async fn read_honors_offset_and_limit() {
        let (_dir, ws) = workspace();
        write(&ws, "a.txt", "l1\nl2\nl3\nl4\n").await;
        let out = ReadFileTool::new(ws)
            .invoke(serde_json::json!({"path": "a.txt", "offset": 2, "limit": 2}))
            .await
            .unwrap();
        assert!(out.contains("     2\tl2"));
        assert!(out.contains("     3\tl3"));
        assert!(!out.contains("l1"));
        assert!(out.contains("showing lines 2-3 of 4"));
    }

    #[tokio::test]
    async fn read_past_end_of_file_explains_instead_of_returning_empty() {
        let (_dir, ws) = workspace();
        write(&ws, "a.txt", "l1\nl2\n").await;
        let out = ReadFileTool::new(ws)
            .invoke(serde_json::json!({"path": "a.txt", "offset": 50}))
            .await
            .unwrap();
        assert!(out.contains("past the end"), "got: {out}");
        assert!(out.contains("2 lines"), "got: {out}");
    }

    #[tokio::test]
    async fn a_big_source_file_reads_as_an_outline() {
        let (_dir, ws) = workspace();
        write(&ws, "config.rs", &long_source()).await;

        let out = ReadFileTool::new(ws)
            .invoke(serde_json::json!({"path": "config.rs"}))
            .await
            .unwrap();

        assert!(out.contains("pub struct Config"));
        assert!(out.contains("pub fn load() -> Self {"));
        assert!(!out.contains("let step_100 = 100;"));
        assert!(out.contains("lines elided"));
    }

    #[tokio::test]
    async fn an_oversized_outline_falls_back_to_the_normal_read_bounds() {
        let (_dir, ws) = workspace();
        let mut source = String::new();
        for i in 0..2_500 {
            source.push_str(&format!(
                "pub const DECLARATION_{i}: &str = \"{}\";\n",
                "x".repeat(80)
            ));
        }
        source.push_str("pub fn hidden_body() {\n");
        for i in 0..1_200 {
            source.push_str(&format!("    let hidden_{i} = {i};\n"));
        }
        source.push_str("}\n");
        write(&ws, "declarations.rs", &source).await;

        let out = ReadFileTool::new(ws)
            .invoke(serde_json::json!({"path": "declarations.rs"}))
            .await
            .unwrap();

        assert!(
            out.chars().count() <= MAX_READ_CHARS + 200,
            "outline escaped the normal character cap: {} chars",
            out.chars().count()
        );
        assert!(out.contains("output capped"), "{out}");
    }

    #[tokio::test]
    async fn an_explicit_window_is_never_outlined() {
        let (_dir, ws) = workspace();
        write(&ws, "config.rs", &long_source()).await;

        let out = ReadFileTool::new(ws)
            .invoke(serde_json::json!({"path": "config.rs", "offset": 100, "limit": 20}))
            .await
            .unwrap();

        // Asking for lines means getting lines.
        assert!(out.contains("let step_94 = 94;"), "{out}");
        assert!(!out.contains("lines elided"));
    }

    #[tokio::test]
    async fn a_read_that_displayed_nothing_grants_no_licence_to_edit() {
        let (_dir, ws) = workspace();
        write(&ws, "f.rs", "let a = 1;\nlet b = 2;\n").await;
        let (read, _write, edit, _state) = gated_tools(&ws);

        // A read past the end renders no lines — it must not count as having
        // seen the file, or the window arithmetic would hand the model a
        // licence to edit content it never received.
        let out = read
            .invoke(serde_json::json!({"path": "f.rs", "offset": 50}))
            .await
            .unwrap();
        assert!(out.contains("past the end"), "{out}");

        let err = edit
            .invoke(serde_json::json!({
                "path": "f.rs", "old_string": "let a = 1;", "new_string": "let a = 9;"
            }))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArguments(_)));
        assert_eq!(read_raw(&ws, "f.rs").await, "let a = 1;\nlet b = 2;\n");
    }

    #[tokio::test]
    async fn a_convention_fires_for_an_absolute_path_too() {
        let (_dir, ws) = workspace();
        write(&ws, "app/main.tsx", "export const App = () => null;\n").await;
        let (read, _write, _edit, state) = gated_tools(&ws);
        state.set_rules(vec![PathRule::new(
            "app/AGENTS.md",
            "Frontend: no default exports.",
            &["app/**".to_string()],
        )]);

        // A model that pasted an absolute path out of a grep must still see
        // the convention governing that file.
        let absolute = ws.resolve("app/main.tsx").unwrap();
        let out = read
            .invoke(serde_json::json!({"path": absolute.to_string_lossy()}))
            .await
            .unwrap();

        assert!(out.contains("no default exports"), "got: {out}");
    }

    #[tokio::test]
    async fn a_failed_read_does_not_burn_a_once_per_session_convention() {
        let (_dir, ws) = workspace();
        write(&ws, "app/real.tsx", "export const App = () => null;\n").await;
        let (read, _write, _edit, state) = gated_tools(&ws);
        state.set_rules(vec![PathRule::new(
            "app/AGENTS.md",
            "Frontend: no default exports.",
            &["app/**".to_string()],
        )]);

        // The file doesn't exist, so the read fails…
        read.invoke(serde_json::json!({"path": "app/missing.tsx"}))
            .await
            .unwrap_err();
        // …and the convention is still waiting for the next real read.
        let out = read
            .invoke(serde_json::json!({"path": "app/real.tsx"}))
            .await
            .unwrap();
        assert!(out.contains("no default exports"), "got: {out}");
    }

    #[tokio::test]
    async fn reading_an_image_attaches_it_instead_of_dumping_bytes() {
        let (_dir, ws) = workspace();
        let img = image::RgbaImage::from_pixel(120, 40, image::Rgba([9, 9, 9, 255]));
        let path = ws.root().join("logo.png");
        image::DynamicImage::ImageRgba8(img).save(&path).unwrap();
        let out = ReadFileTool::new(ws.clone())
            .invoke(serde_json::json!({"path": "logo.png"}))
            .await
            .unwrap();
        let (cleaned, paths) =
            harness_core::attach::extract_image_markers(&out, "(image attached below)").unwrap();
        assert_eq!(paths.len(), 1);
        assert!(paths[0].ends_with("logo.png"), "{paths:?}");
        assert!(cleaned.contains("120×40"), "{cleaned}");
        assert!(!cleaned.contains("\u{fffd}"), "no garbled bytes: {cleaned}");
    }
}
