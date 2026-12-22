//! Import an explicit memory directory without switching HOME. Only a CLI
//! review carries this source through to the commit-time rescan.
use super::{sources, workspace, Inbox, Sources};
use crate::{HistoryError, HistoryStore};
use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemorySource {
    Claude,
    Codex,
}

impl MemorySource {
    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
        }
    }
}
#[derive(Clone)]
pub(super) struct Selection {
    pub source: MemorySource,
    pub path: Option<PathBuf>,
}

fn write_new(path: &Path, body: &str) -> io::Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)?.write_all(body.as_bytes())
}

impl HistoryStore {
    pub fn import_inbox(
        &self,
        root: &Path,
        source: MemorySource,
        folder: Option<PathBuf>,
    ) -> Result<Inbox, HistoryError> {
        let mut sources = Sources::local()?;
        let path = if let Some(path) = folder {
            if !path.symlink_metadata()?.is_dir() {
                return Err(io::Error::other(format!(
                    "Expected an unlinked memory directory at {}",
                    path.display()
                ))
                .into());
            }
            Some(path.canonicalize()?)
        } else {
            None
        };
        sources.selection = Some(Selection { source, path });
        let mut inbox = self.scan_sources(&workspace(root)?, &sources)?;
        inbox.selection = sources.selection;
        Ok(inbox)
    }

    pub fn import_copies(
        &self,
        root: &Path,
        inbox: &Inbox,
        selected: &[String],
        edits: &HashMap<String, String>,
    ) -> Result<(), HistoryError> {
        let mut sources = Sources::local()?;
        sources.selection = inbox.selection.clone();
        self.apply_copies(
            &workspace(root)?,
            &sources,
            selected,
            &inbox.pending(),
            &[],
            edits,
        )
    }

    /// Stage Markdown in a new directory only. Never write into another
    /// agent's private state or include global personal notes.
    pub fn export_memories(&self, root: &Path, destination: &Path) -> Result<usize, HistoryError> {
        let notes: Vec<_> = self
            .project_memories(&workspace(root)?)?
            .into_iter()
            .filter(|n| n.source != "Personal")
            .collect();
        if notes.is_empty() {
            return Err(io::Error::other("No project memories to export").into());
        }
        let mut index = String::new();
        for n in &notes {
            index.push_str(&format!("# {}\n", n.title.replace(['\r', '\n'], " ")));
            let mut fence = None;
            for line in n.body.lines() {
                sources::update_fence(line, &mut fence);
                if fence.is_none() && line.starts_with("# ") {
                    index.push('#');
                }
                index.push_str(line);
                index.push('\n');
            }
            if let Some(end) = fence {
                index.push_str(end);
                index.push('\n');
            }
            index.push('\n');
            if index.len() as u64 > sources::FILE_LIMIT || notes.len() > sources::NOTE_LIMIT {
                return Err(io::Error::other(
                    "Export exceeds the 2 MiB or 1,000-note import limit",
                )
                .into());
            }
        }
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(destination)?;
        let claude = destination.join("claude");
        let codex = destination.join("codex");
        builder.create(&claude)?;
        builder.create(&codex)?;
        for (i, n) in notes.iter().enumerate() {
            write_new(&claude.join(format!("{:04}.md", i + 1)), &n.body)?;
        }
        write_new(&codex.join("MEMORY.md"), &index)?;
        Ok(notes.len())
    }
}
