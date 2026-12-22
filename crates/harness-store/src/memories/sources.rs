//! Allowlisted Markdown sources only. Never open session logs, raw memory
//! dumps, extensions or files referenced by links in the notes.
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use super::fingerprint;

use super::{Inbox, Note};

pub(super) const NOTE_LIMIT: usize = 1_000;
pub(super) const FILE_LIMIT: u64 = 2 * 1024 * 1024;
const SCAN_LIMIT: usize = 8 * 1024 * 1024;

pub(super) struct Sources {
    pub claude: PathBuf,
    pub codex: PathBuf,
    pub selection: Option<super::portable::Selection>,
}

impl Sources {
    pub fn local() -> io::Result<Self> {
        let home = dirs::home_dir()
            .ok_or_else(|| io::Error::other("Cannot locate home for memory discovery"))?;
        let config = |key: &str, dir: &str| {
            std::env::var_os(key)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| home.join(dir))
        };
        Ok(Self {
            selection: None,
            claude: config("CLAUDE_CONFIG_DIR", ".claude"),
            codex: config("CODEX_HOME", ".codex"),
        })
    }

    pub fn scan(&self, root: &str) -> Inbox {
        let mut out = Inbox::default();
        let mut remaining = SCAN_LIMIT;
        let slug: String = super::repository_root(root)
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let custom = self.selection.as_ref().and_then(|s| s.path.as_ref());
        let mut read = |source: &str, base: &Path, parts: &[&str]| -> io::Result<()> {
            if self
                .selection
                .as_ref()
                .is_some_and(|s| s.source.name() != source)
            {
                return Ok(());
            }
            let (base, parts) = match custom {
                Some(path) => (path.as_path(), &[][..]),
                None => (base, parts),
            };
            let mut dir = base.to_owned();
            for child in std::iter::once("").chain(parts.iter().copied()) {
                if !child.is_empty() {
                    dir.push(child);
                }
                match dir.symlink_metadata() {
                    Ok(meta) if meta.is_dir() => {}
                    Ok(_) => {
                        return Err(io::Error::other(
                            "skipped linked or non-directory memory folder",
                        ))
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                    Err(e) => return Err(e),
                }
            }
            let mut paths = Vec::new();
            for entry in fs::read_dir(&dir)? {
                let path = entry?.path();
                let allowed = if source == "Claude" {
                    path.extension().is_some_and(|ext| ext == "md")
                } else {
                    matches!(
                        path.file_name().and_then(|s| s.to_str()),
                        Some("MEMORY.md" | "memory_summary.md")
                    )
                };
                if allowed {
                    paths.push(path);
                }
            }
            paths.sort();
            for path in paths {
                if remaining == 0 || out.available.len() >= NOTE_LIMIT {
                    return Err(io::Error::other("memory scan limit reached"));
                }
                match note_text(&path, &mut remaining) {
                    Ok(body) => {
                        let Some(filename) = path.file_name().and_then(|f| f.to_str()) else {
                            out.warnings
                                .push(format!("{source} skipped an invalid filename"));
                            continue;
                        };
                        let identity = match custom {
                            Some(folder) => {
                                format!("{}:{filename}", fingerprint(&folder.to_string_lossy()))
                            }
                            None => filename.to_owned(),
                        };
                        add(
                            &mut out,
                            root,
                            source,
                            filename,
                            &identity,
                            &body.replace("\r\n", "\n"),
                        )?;
                    }
                    Err(e) => out
                        .warnings
                        .push(format!("{source} skipped a memory file ({e})")),
                }
            }
            Ok(())
        };
        let claude = read("Claude", &self.claude, &["projects", &slug, "memory"]);
        let codex = read("Codex", &self.codex, &["memories"]);
        for (source, result) in [("Claude", claude), ("Codex", codex)] {
            if let Err(e) = result {
                out.warnings
                    .push(format!("Could not scan {source} memories ({e})"));
            }
        }
        out
    }
}

fn note_text(path: &Path, remaining: &mut usize) -> io::Result<String> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    let limit = FILE_LIMIT.min(*remaining as u64);
    if meta.len() > limit {
        return Err(io::Error::other("size limit exceeded"));
    }
    let mut text = String::new();
    fs::File::open(path)?
        .take(limit + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > limit {
        return Err(io::Error::other("size limit exceeded"));
    }
    *remaining -= text.len();
    Ok(text)
}

/// Heading-like comments inside Markdown examples are part of the note.
/// The same boundaries must hold when combining notes into one index.
pub(super) fn update_fence(line: &str, fence: &mut Option<&'static str>) {
    let trimmed = line.trim_start();
    for delimiter in ["```", "~~~"] {
        if trimmed.starts_with(delimiter) {
            if *fence == Some(delimiter) {
                *fence = None;
            } else if fence.is_none() {
                *fence = Some(delimiter);
            }
        }
    }
}

fn add(
    out: &mut Inbox,
    root: &str,
    source: &str,
    filename: &str,
    identity: &str,
    body: &str,
) -> io::Result<()> {
    let mut sections = vec![0];
    if source == "Codex" {
        let marker = if filename == "MEMORY.md" { "# " } else { "## " };
        let mut offset = 0;
        let mut fence = None;
        for line in body.split_inclusive('\n') {
            update_fence(line, &mut fence);
            if fence.is_none() && offset > 0 && line.starts_with(marker) {
                sections.push(offset);
            }
            offset += line.len();
        }
    }
    sections.push(body.len());
    let mut occurrences = HashMap::new();
    for range in sections.windows(2) {
        let text = body[range[0]..range[1]].trim();
        if text.is_empty() {
            continue;
        }
        if out.available.len() >= NOTE_LIMIT {
            return Err(io::Error::other("memory scan limit reached"));
        }
        let heading = text
            .lines()
            .next()
            .and_then(|line| line.strip_prefix('#'))
            .map(|s| s.trim_start_matches('#').trim());
        let name = if text.starts_with("---\n") {
            text.lines()
                .skip(1)
                .take_while(|l| *l != "---")
                .find_map(|l| l.strip_prefix("name:"))
                .map(str::trim)
        } else {
            None
        };
        let title = name
            .or(heading)
            .filter(|s| !s.is_empty())
            .unwrap_or(filename.trim_end_matches(".md"));
        let key = if source == "Claude" {
            ""
        } else {
            heading.unwrap_or("")
        };
        let ordinal = occurrences.entry(key).or_insert(0usize);
        // Even an unselected filename or section heading can be sensitive.
        let identity = format!("{root}\0{source}\0{identity}\0{key}\0{ordinal}");
        let origin = fingerprint(&identity);
        *ordinal += 1;
        let revision = fingerprint(&format!("{origin}\0{text}"));
        out.available.push(Note {
            origin,
            upstream: revision.clone(),
            revision,
            changes: None,
            source: source.into(),
            title: title.chars().take(150).collect(),
            body: text.into(),
            update: false,
            dismissed: false,
        });
    }
    Ok(())
}
