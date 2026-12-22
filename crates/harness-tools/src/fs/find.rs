//! `find_files` and `search_files` — locating things.
//!
//! Glob discovery and ripgrep-style content search, both in-process, both
//! honouring `.gitignore`, and both confined to the workspace sandbox.

use std::path::Path;

use async_trait::async_trait;
use serde::Deserialize;

use crate::sandbox::Workspace;
use crate::{CallContext, ToolError, TypedTool};

use globset::GlobBuilder;
use regex::RegexBuilder;

use super::{DEFAULT_MAX_RESULTS, FIND_FILES_TOOL, MAX_SEARCH_FILE_BYTES, SEARCH_FILES_TOOL};

/// The most result lines one `search_files` call returns, whatever the model
/// asks for: past this a search is a dump, not an answer.
const MAX_SEARCH_RESULTS: usize = 500;
/// A matching line is clipped to this many characters. A grep hit only has
/// to say where to look; minified bundles and lockfiles otherwise put whole
/// kilobytes per hit into the context.
const SEARCH_LINE_CHARS: usize = 300;
/// Content mode shows at most this many hits per file, so one noisy file
/// can't spend the whole result budget.
const MATCHES_PER_FILE: usize = 20;

/// Find files by glob pattern (the agent's `Glob`), respecting `.gitignore`.
pub struct FindFilesTool {
    workspace: Workspace,
}

impl FindFilesTool {
    pub fn new(workspace: Workspace) -> Self {
        Self { workspace }
    }
}

/// Arguments to `find_files`.
#[derive(Deserialize, schemars::JsonSchema)]
pub struct FindFilesArgs {
    /// Glob pattern, e.g. `**/*.rs`.
    pub pattern: String,
    /// Cap on the number of paths returned (default 200).
    pub max_results: Option<usize>,
}

#[async_trait]
impl TypedTool for FindFilesTool {
    const NAME: &'static str = FIND_FILES_TOOL;
    type Args = FindFilesArgs;

    fn description(&self) -> &str {
        "Find files by glob pattern relative to the workspace root, e.g. `**/*.rs`, \
         `src/**/*.ts`, `*.toml`. `*` does not cross directory boundaries; use `**` to \
         recurse. Respects .gitignore. Returns paths, most-recently-modified first."
    }

    async fn run(&self, args: FindFilesArgs, _call: &CallContext) -> Result<String, ToolError> {
        let pattern = args.pattern;
        let max_results = args
            .max_results
            .unwrap_or(DEFAULT_MAX_RESULTS)
            .min(DEFAULT_MAX_RESULTS);
        let root = self.workspace.root().to_path_buf();

        let results =
            tokio::task::spawn_blocking(move || find_blocking(&root, &pattern, max_results))
                .await
                .map_err(|e| ToolError::Execution(format!("find task: {e}")))??;

        if results.is_empty() {
            Ok("no files match the pattern".to_string())
        } else {
            Ok(results.join("\n"))
        }
    }
}

fn find_blocking(root: &Path, pattern: &str, max_results: usize) -> Result<Vec<String>, ToolError> {
    let matcher = GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .map_err(|e| ToolError::InvalidArguments(format!("invalid glob `{pattern}`: {e}")))?
        .compile_matcher();

    // Collect (modified-time, relative-path) so we can sort newest-first.
    let mut hits: Vec<(std::time::SystemTime, String)> = Vec::new();
    for entry in ignore::Walk::new(root).flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let rel = entry.path().strip_prefix(root).unwrap_or(entry.path());
        if !matcher.is_match(rel) {
            continue;
        }
        let mtime = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .unwrap_or(std::time::UNIX_EPOCH);
        hits.push((mtime, rel.display().to_string()));
    }

    hits.sort_by_key(|hit| std::cmp::Reverse(hit.0));
    hits.truncate(max_results);
    Ok(hits.into_iter().map(|(_, p)| p).collect())
}

/// Search file contents with a regular expression (the agent's `Grep`).
pub struct SearchTool {
    workspace: Workspace,
}

impl SearchTool {
    pub fn new(workspace: Workspace) -> Self {
        Self { workspace }
    }
}

/// Arguments to `search_files`.
#[derive(Deserialize, schemars::JsonSchema)]
pub struct SearchArgs {
    /// Regular expression to search for.
    pub pattern: String,
    /// Subdirectory or file to restrict the search to.
    pub path: Option<String>,
    /// Filename filter, e.g. `*.rs` or `**/*.ts`.
    pub glob: Option<String>,
    /// How to report matches (default `content`).
    #[serde(default)]
    pub output_mode: OutputMode,
    /// Case-insensitive matching.
    #[serde(default)]
    pub case_insensitive: bool,
    /// Cap on the number of result lines (default 200, at most 500).
    pub max_results: Option<usize>,
}

#[async_trait]
impl TypedTool for SearchTool {
    const NAME: &'static str = SEARCH_FILES_TOOL;
    type Args = SearchArgs;

    fn description(&self) -> &str {
        "Search workspace text by regex, respecting .gitignore. Modes: content (path:line:text), \
         files_with_matches, count, definitions (named spans) or references (identifier hits, \
         no scope resolution). Symbol modes cover Rust, Python, Go, JS and TS up to 2 MiB."
    }

    async fn run(&self, args: SearchArgs, _call: &CallContext) -> Result<String, ToolError> {
        let pattern = args.pattern;
        let glob = args.glob;
        let mode = args.output_mode;
        let case_insensitive = args.case_insensitive;
        let max_results = args
            .max_results
            .unwrap_or(DEFAULT_MAX_RESULTS)
            .clamp(1, MAX_SEARCH_RESULTS);
        let root = self.workspace.root().to_path_buf();
        // `path` is resolved through the sandbox so it cannot escape the workspace.
        let search_root = match &args.path {
            Some(p) => self.workspace.resolve(p)?,
            None => root.clone(),
        };

        let found = tokio::task::spawn_blocking(move || {
            grep_blocking(GrepOpts {
                root: &root,
                search_root: &search_root,
                pattern: &pattern,
                glob: glob.as_deref(),
                mode,
                case_insensitive,
                max_results,
            })
        })
        .await
        .map_err(|e| ToolError::Execution(format!("search task: {e}")))??;

        if found.lines.is_empty() {
            return Ok("no matches".to_string());
        }
        let mut out = found.lines.join("\n");
        // Say what was cut, so the model narrows the search instead of
        // reasoning from a silently partial list.
        if found.capped {
            out.push_str(&format!(
                "\n[results capped at {max_results} lines; narrow with `path` or `glob`, or use \
                 output_mode `files_with_matches`]"
            ));
        }
        if found.clipped_lines > 0 {
            out.push_str(&format!(
                "\n[{} long lines clipped to {SEARCH_LINE_CHARS} chars; read_file shows them whole]",
                found.clipped_lines
            ));
        }
        Ok(out)
    }
}

/// How `search_files` reports matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutputMode {
    /// `path:line:text` for every matching line (default).
    #[default]
    Content,
    /// Just the paths of files containing a match.
    FilesWithMatches,
    /// `path:count` of matching lines per file.
    Count,
    Definitions,
    References,
}

struct GrepOpts<'a> {
    root: &'a Path,
    search_root: &'a Path,
    pattern: &'a str,
    glob: Option<&'a str>,
    mode: OutputMode,
    case_insensitive: bool,
    max_results: usize,
}

/// What a search found, and what it left out.
#[derive(Default)]
struct Found {
    lines: Vec<String>,
    /// The result-line cap stopped the walk early.
    capped: bool,
    /// Matching lines shown clipped.
    clipped_lines: usize,
}

fn grep_blocking(opts: GrepOpts<'_>) -> Result<Found, ToolError> {
    let re = RegexBuilder::new(opts.pattern)
        .case_insensitive(opts.case_insensitive)
        .build()
        .map_err(|e| ToolError::InvalidArguments(format!("invalid regex: {e}")))?;

    let glob_matcher = match opts.glob {
        Some(g) => Some(
            GlobBuilder::new(g)
                .literal_separator(true)
                .build()
                .map_err(|e| ToolError::InvalidArguments(format!("invalid glob `{g}`: {e}")))?
                .compile_matcher(),
        ),
        None => None,
    };

    let mut found = Found::default();
    let out = &mut found.lines;
    for entry in ignore::Walk::new(opts.search_root).flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        let rel = path.strip_prefix(opts.root).unwrap_or(path);
        if let Some(m) = &glob_matcher {
            if !m.is_match(rel) {
                continue;
            }
        }
        let symbols = matches!(opts.mode, OutputMode::Definitions | OutputMode::References);
        if symbols && super::outline::language_for(path).is_none() {
            continue;
        }
        if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_SEARCH_FILE_BYTES) {
            continue;
        }
        let Ok(contents) = std::fs::read_to_string(path) else {
            continue; // skip binary / unreadable files
        };

        // The cap is reported only when a result is actually left out, not
        // when the last one shown happens to fill it.
        let full = |out: &Vec<String>| out.len() >= opts.max_results;
        match opts.mode {
            OutputMode::Definitions | OutputMode::References => {
                if contents.len() as u64 > super::outline::MAX_OUTLINE_BYTES {
                    continue;
                }
                let definitions = opts.mode == OutputMode::Definitions;
                super::symbols::visit(path, &contents, definitions, |name, start, end| {
                    if re.is_match(name) {
                        if full(out) {
                            found.capped = true;
                            return false;
                        }
                        let lines = if definitions {
                            format!("{start}-{end}")
                        } else {
                            start.to_string()
                        };
                        let name = harness_core::text::ellipsize(name, SEARCH_LINE_CHARS);
                        out.push(format!("{}:{lines}:{name}", rel.display()));
                    }
                    true
                })
                .map_err(|e| ToolError::Execution(format!("parsing {}: {e}", rel.display())))?;
                if found.capped {
                    return Ok(found);
                }
            }
            OutputMode::FilesWithMatches => {
                if contents.lines().any(|l| re.is_match(l)) {
                    if full(out) {
                        found.capped = true;
                        return Ok(found);
                    }
                    out.push(rel.display().to_string());
                }
            }
            OutputMode::Count => {
                let n = contents.lines().filter(|l| re.is_match(l)).count();
                if n > 0 {
                    if full(out) {
                        found.capped = true;
                        return Ok(found);
                    }
                    out.push(format!("{}:{n}", rel.display()));
                }
            }
            OutputMode::Content => {
                let mut hits = contents.lines().enumerate().filter(|(_, l)| re.is_match(l));
                for (i, line) in hits.by_ref().take(MATCHES_PER_FILE) {
                    if full(out) {
                        found.capped = true;
                        return Ok(found);
                    }
                    let line = line.trim_end();
                    let mut shown: String = line.chars().take(SEARCH_LINE_CHARS).collect();
                    if shown.len() < line.len() {
                        shown.push('…');
                        found.clipped_lines += 1;
                    }
                    out.push(format!("{}:{}:{shown}", rel.display(), i + 1));
                }
                let more = hits.count();
                if more > 0 {
                    // A note, not a result: it doesn't take a result slot.
                    out.push(format!(
                        "{}: … {more} more matches in this file",
                        rel.display()
                    ));
                }
            }
        }
    }
    Ok(found)
}

/// Every path under `root` that a gitignore-aware walk reaches, relative to
/// `root` with `/` separators, directories suffixed `/`, at most `limit`
/// entries in walk order. For a host's path completion — cheap enough to
/// rebuild every couple of seconds on a normal repo.
pub fn workspace_paths(root: &std::path::Path, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    // `.gitignore` applies even outside a git checkout: a scratch directory
    // with a `target/` is still better off without it in the list.
    let walk = ignore::WalkBuilder::new(root)
        .require_git(false)
        .sort_by_file_name(|a, b| a.cmp(b))
        .build();
    for entry in walk.flatten() {
        if out.len() >= limit {
            break;
        }
        let path = entry.path();
        if path == root {
            continue;
        }
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let mut text = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        if entry.file_type().is_some_and(|t| t.is_dir()) {
            text.push('/');
        }
        out.push(text);
    }
    out
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::fs::testkit::*;
    use crate::TypedTool;

    #[tokio::test]
    async fn symbol_search_skips_comments_literals_and_partial_identifiers() {
        let (_dir, ws) = workspace();
        write(
            &ws,
            "f.rs",
            "fn load() {\n}\n// load\nfn run() { load(); let _ = \"load\"; }\n",
        )
        .await;
        let tool = SearchTool::new(ws);
        for (mode, line) in [
            ("definitions", "f.rs:1-2:load"),
            ("references", "f.rs:4:load"),
        ] {
            let result = tool
                .invoke(serde_json::json!({"pattern":"^load$","output_mode":mode}))
                .await
                .unwrap();
            assert_eq!(result, line);
        }
    }

    #[tokio::test]
    async fn find_files_matches_glob_recursively() {
        let (_dir, ws) = workspace();
        write(&ws, "src/main.rs", "fn main() {}").await;
        write(&ws, "src/lib/util.rs", "// util").await;
        write(&ws, "README.md", "# readme").await;

        let out = FindFilesTool::new(ws.clone())
            .invoke(serde_json::json!({"pattern": "**/*.rs"}))
            .await
            .unwrap();
        assert!(out.contains("src/main.rs"));
        assert!(out.contains("src/lib/util.rs"));
        assert!(!out.contains("README.md"));
    }

    #[tokio::test]
    async fn find_files_star_does_not_cross_directories() {
        let (_dir, ws) = workspace();
        write(&ws, "top.rs", "// top").await;
        write(&ws, "src/deep.rs", "// deep").await;
        let out = FindFilesTool::new(ws)
            .invoke(serde_json::json!({"pattern": "*.rs"}))
            .await
            .unwrap();
        assert!(out.contains("top.rs"));
        assert!(!out.contains("deep.rs"));
    }

    #[tokio::test]
    async fn search_content_mode_uses_regex() {
        let (_dir, ws) = workspace();
        write(&ws, "code.rs", "fn main() {}\nlet ox = 1;\n").await;
        let out = SearchTool::new(ws)
            .invoke(serde_json::json!({"pattern": r"\blet\b"}))
            .await
            .unwrap();
        assert!(out.contains("code.rs:2:"));
        assert!(!out.contains("code.rs:1:"));
    }

    #[tokio::test]
    async fn search_files_with_matches_mode_returns_paths() {
        let (_dir, ws) = workspace();
        write(&ws, "a.rs", "needle here").await;
        write(&ws, "b.txt", "needle there").await;
        let out = SearchTool::new(ws)
            .invoke(serde_json::json!({
                "pattern": "needle",
                "output_mode": "files_with_matches",
                "glob": "*.rs"
            }))
            .await
            .unwrap();
        assert!(out.contains("a.rs"));
        assert!(!out.contains("b.txt")); // filtered out by glob
    }

    #[tokio::test]
    async fn search_count_mode_reports_per_file_counts() {
        let (_dir, ws) = workspace();
        write(&ws, "c.rs", "ox\nox\nno\n").await;
        let out = SearchTool::new(ws)
            .invoke(serde_json::json!({"pattern": "ox", "output_mode": "count"}))
            .await
            .unwrap();
        assert!(out.contains("c.rs:2"));
    }

    /// A noisy file can't spend the whole budget, a minified line can't put
    /// kilobytes into the context, and every cut is said out loud.
    #[tokio::test]
    async fn search_caps_hits_per_file_clips_long_lines_and_says_so() {
        let (_dir, ws) = workspace();
        write(&ws, "noisy.txt", &"ox\n".repeat(50)).await;
        write(&ws, "min.js", &format!("ox{}\n", "y".repeat(5000))).await;
        let out = SearchTool::new(ws.clone())
            .invoke(serde_json::json!({"pattern": "ox", "path": "noisy.txt"}))
            .await
            .unwrap();
        assert_eq!(
            out.lines().filter(|l| l.ends_with(":ox")).count(),
            MATCHES_PER_FILE
        );
        assert!(
            out.contains("noisy.txt: … 30 more matches in this file"),
            "{out}"
        );

        let out = SearchTool::new(ws.clone())
            .invoke(serde_json::json!({"pattern": "ox", "path": "min.js"}))
            .await
            .unwrap();
        assert!(out.len() < SEARCH_LINE_CHARS + 200, "{} chars", out.len());
        assert!(out.contains("1 long lines clipped"), "{out}");

        let out = SearchTool::new(ws)
            .invoke(serde_json::json!({"pattern": "ox", "path": "noisy.txt", "max_results": 5}))
            .await
            .unwrap();
        assert_eq!(out.lines().filter(|l| l.ends_with(":ox")).count(), 5);
        assert!(out.contains("[results capped at 5 lines"), "{out}");

        // Exactly filling the cap leaves nothing out, so nothing is capped.
        let (_dir2, ws2) = workspace();
        write(&ws2, "three.txt", "ox\nox\nox\n").await;
        let out = SearchTool::new(ws2)
            .invoke(serde_json::json!({"pattern": "ox", "max_results": 3}))
            .await
            .unwrap();
        assert!(!out.contains("capped"), "{out}");
    }

    #[tokio::test]
    async fn search_case_insensitive() {
        let (_dir, ws) = workspace();
        write(&ws, "c.rs", "Oxen\n").await;
        let out = SearchTool::new(ws)
            .invoke(serde_json::json!({"pattern": "oxen", "case_insensitive": true}))
            .await
            .unwrap();
        assert!(out.contains("c.rs:1:"));
    }

    #[test]
    fn workspace_paths_are_relative_gitignore_aware_and_mark_directories() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("target")).unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), "").unwrap();
        std::fs::write(dir.path().join("target/out.o"), "").unwrap();
        std::fs::write(dir.path().join(".gitignore"), "target/\n").unwrap();
        let paths = workspace_paths(dir.path(), 100);
        assert!(paths.contains(&"src/".to_string()), "{paths:?}");
        assert!(paths.contains(&"src/lib.rs".to_string()), "{paths:?}");
        assert!(!paths.iter().any(|p| p.starts_with("target")), "{paths:?}");
        assert_eq!(workspace_paths(dir.path(), 1).len(), 1);
    }
}
