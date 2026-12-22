//! User-approved local snapshots. Discovery never changes the library.
//! A revision binds the approval to the exact source, project and preview.
use std::collections::HashMap;
use std::path::Path;

use rusqlite::{params, Connection};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::{HistoryError, HistoryStore};
use sources::Sources;

mod native;
mod portable;
pub use native::{memory_sensitive, repository_root, MemoryChange, MemoryMode};
pub use portable::MemorySource;
mod sources;
#[cfg(test)]
mod tests;

#[derive(Debug, Serialize)]
pub struct Note {
    #[serde(skip)]
    origin: String,
    #[serde(skip)]
    upstream: String,
    pub changes: Option<String>,
    pub revision: String,
    pub source: String,
    pub title: String,
    pub body: String,
    pub update: bool,
    pub dismissed: bool,
}

#[derive(Default, Serialize)]
pub struct Inbox {
    pub available: Vec<Note>,
    pub saved: Vec<Note>,
    pub warnings: Vec<String>,
    pub mode: MemoryMode,
    pub undo: Option<String>,
    #[serde(skip)]
    selection: Option<portable::Selection>,
}

#[derive(Default)]
pub struct MemoryCounts {
    pub claude: usize,
    pub codex: usize,
    pub saved: usize,
    pub additions: usize,
    pub updates: usize,
    /// Previously dismissed additions and updates are still eligible for sync.
    pub skipped: usize,
}

impl MemoryCounts {
    pub fn total(&self) -> usize {
        self.saved + self.additions
    }
}

impl Inbox {
    /// Count each origin once, including project copies whose source is gone.
    /// An incoming update replaces a saved copy, so only additions grow the total.
    pub fn counts(&self) -> MemoryCounts {
        let mut counts = MemoryCounts {
            saved: self.saved.len(),
            ..Default::default()
        };
        for note in &self.available {
            counts.skipped += usize::from(note.dismissed);
            if note.update {
                counts.updates += 1;
            } else {
                counts.additions += 1;
            }
        }
        for note in self
            .saved
            .iter()
            .chain(self.available.iter().filter(|n| !n.update))
        {
            match note.source.as_str() {
                "Claude" => counts.claude += 1,
                "Codex" => counts.codex += 1,
                _ => {}
            }
        }
        counts
    }

    /// Sync includes skipped revisions. Only pending ones need a new dismissal.
    pub fn sync_revisions(&self) -> Vec<String> {
        self.available.iter().map(|n| n.revision.clone()).collect()
    }

    pub fn pending(&self) -> Vec<String> {
        self.available
            .iter()
            .filter(|n| !n.dismissed)
            .map(|n| n.revision.clone())
            .collect()
    }

    /// No memory text or filenames need to reach a passive notification.
    pub fn notification(mut self) -> Self {
        self.saved.clear();
        self.undo = None;
        self.available.retain(|n| !n.dismissed);
        for n in &mut self.available {
            n.title.clear();
            n.body.clear();
            n.changes = None;
        }
        self
    }
}

fn workspace(root: &Path) -> Result<String, HistoryError> {
    root.canonicalize()?
        .into_os_string()
        .into_string()
        .map_err(|_| std::io::Error::other("Memory requires a UTF-8 project path").into())
}

fn fingerprint(text: &str) -> String {
    format!("{:x}", Sha256::digest(text))
}

// SQLite keeps the last imported upstream revision even after a local edit.
// The public revision tracks the actual approved contents used by recall.
fn saved_notes(conn: &Connection, root: &str) -> Result<Vec<Note>, HistoryError> {
    let mut stmt = conn.prepare(
        "SELECT origin, revision, source, title, body FROM project_memories
         WHERE workspace=? AND revision IS NOT NULL ORDER BY source,title,origin",
    )?;
    let notes = stmt.query_map([root], |row| {
        let origin: String = row.get(0)?;
        let body: String = row.get(4)?;
        Ok(Note {
            revision: fingerprint(&format!("{origin}\0{body}")),
            origin,
            body,
            upstream: row.get(1)?,
            source: row.get(2)?,
            title: row.get(3)?,
            update: false,
            dismissed: false,
            changes: None,
        })
    })?;
    let mut notes = notes.collect::<Result<Vec<_>, _>>()?;
    native::append(conn, root, &mut notes)?;
    Ok(notes)
}

fn reconcile(conn: &Connection, root: &str, mut inbox: Inbox) -> Result<Inbox, HistoryError> {
    inbox.saved = saved_notes(conn, root)?;
    let saved: HashMap<_, _> = inbox.saved.iter().map(|n| (&n.origin, n)).collect();
    let mut stmt = conn.prepare("SELECT origin, seen FROM project_memories WHERE workspace=?")?;
    let seen = stmt
        .query_map([root], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<HashMap<_, _>, _>>()?;
    inbox.available.retain_mut(|n| {
        n.dismissed = seen.get(&n.origin) == Some(&n.upstream);
        let Some(old) = saved.get(&n.origin) else {
            return true;
        };
        if old.upstream == n.upstream {
            return false;
        }
        // A preview also approves replacing a specific local version.
        n.revision = fingerprint(&format!("{}\0{}", n.upstream, old.revision));
        n.update = true;
        true
    });
    inbox.available.sort_by_key(|n| n.dismissed);
    Ok(inbox)
}

impl HistoryStore {
    pub fn native_workspace(&self, session: &str) -> Result<String, HistoryError> {
        use rusqlite::OptionalExtension;
        self.lock()?
            .query_row(
                "SELECT workspace FROM sessions WHERE id=? AND source=''",
                [session],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| HistoryError::SessionNotFound(session.into()))
    }

    pub fn memory_inbox(&self, root: &Path) -> Result<Inbox, HistoryError> {
        self.scan_sources(&workspace(root)?, &Sources::local()?)
    }

    /// A focus check never computes line diffs or hands saved bodies to the renderer.
    pub fn memory_notification(&self, root: &Path) -> Result<Inbox, HistoryError> {
        let root = workspace(root)?;
        let raw = Sources::local()?.scan(&root);
        Ok(reconcile(&*self.lock()?, &root, raw)?.notification())
    }

    pub fn review_memories(
        &self,
        root: &Path,
        import: &[String],
        seen: &[String],
        forget: &[String],
    ) -> Result<(), HistoryError> {
        self.review_copies(root, import, seen, forget, &HashMap::new())
    }

    /// The agent already holds a canonical workspace. Never read another
    /// application's files on a model turn.
    pub fn project_memories(&self, root: &str) -> Result<Vec<Note>, HistoryError> {
        saved_notes(&*self.lock()?, root)
    }

    fn scan_sources(&self, root: &str, sources: &Sources) -> Result<Inbox, HistoryError> {
        let raw = sources.scan(root);
        let mut inbox = reconcile(&*self.lock()?, root, raw)?;
        inbox.mode = self.memory_mode(root)?;
        inbox.undo = self.last_memory_change(root)?;
        let saved: HashMap<_, _> = inbox.saved.iter().map(|n| (&n.origin, n)).collect();
        for n in &mut inbox.available {
            if let Some(old) = saved.get(&n.origin) {
                let diff = similar::TextDiff::configure()
                    .timeout(std::time::Duration::from_millis(25))
                    .diff_lines(&old.body, &n.body);
                n.changes = Some(diff.unified_diff().context_radius(2).to_string());
            }
        }
        Ok(inbox)
    }

    pub fn review_copies(
        &self,
        root: &Path,
        import: &[String],
        seen: &[String],
        forget: &[String],
        edits: &HashMap<String, String>,
    ) -> Result<(), HistoryError> {
        self.apply_copies(
            &workspace(root)?,
            &Sources::local()?,
            import,
            seen,
            forget,
            edits,
        )
    }

    #[cfg(test)]
    fn apply_sources(
        &self,
        root: &str,
        sources: &Sources,
        import: &[String],
        seen: &[String],
        forget: &[String],
    ) -> Result<(), HistoryError> {
        self.apply_copies(root, sources, import, seen, forget, &HashMap::new())
    }

    fn apply_copies(
        &self,
        root: &str,
        sources: &Sources,
        import: &[String],
        seen: &[String],
        forget: &[String],
        edits: &HashMap<String, String>,
    ) -> Result<(), HistoryError> {
        if edits
            .values()
            .any(|body| body.trim().is_empty() || body.len() as u64 > sources::FILE_LIMIT)
        {
            return Err(HistoryError::InvalidMemory);
        }
        let raw = if import.is_empty() && seen.is_empty() {
            Inbox::default()
        } else {
            sources.scan(root)
        };
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let inbox = reconcile(&tx, root, raw)?;
        let available: HashMap<_, _> = inbox.available.iter().map(|n| (&n.revision, n)).collect();
        let saved: HashMap<_, _> = inbox.saved.iter().map(|n| (&n.revision, n)).collect();
        for revision in forget {
            let n = saved.get(revision).ok_or(HistoryError::StaleMemory)?;
            if native::is_native(n) {
                tx.execute("DELETE FROM native_memories WHERE revision=?", [revision])?;
                continue;
            }
            tx.execute(
                "UPDATE project_memories SET revision=NULL,source=NULL,title=NULL,body=NULL
                WHERE workspace=? AND origin=?",
                params![root, n.origin],
            )?;
        }
        for (revision, body) in edits {
            if import.contains(revision) {
                continue;
            }
            let n = saved
                .get(revision)
                .filter(|_| !forget.contains(revision))
                .ok_or(HistoryError::StaleMemory)?;
            if native::is_native(n) {
                native::edit(&tx, root, revision, body)?;
                continue;
            }
            tx.execute(
                "UPDATE project_memories SET body=? WHERE workspace=? AND origin=?",
                params![body, root, n.origin],
            )?;
        }
        for revision in seen {
            let n = available.get(revision).ok_or(HistoryError::StaleMemory)?;
            tx.execute(
                "INSERT INTO project_memories(workspace,origin,seen) VALUES (?,?,?)
                ON CONFLICT(workspace,origin) DO UPDATE SET seen=excluded.seen",
                params![root, n.origin, n.upstream],
            )?;
        }
        for revision in import {
            let n = available.get(revision).ok_or(HistoryError::StaleMemory)?;
            let body = edits.get(revision).unwrap_or(&n.body);
            tx.execute(
                "INSERT INTO project_memories(workspace,origin,seen,revision,source,title,body)
                VALUES (?1,?2,?3,?3,?4,?5,?6) ON CONFLICT(workspace,origin) DO UPDATE SET
                seen=excluded.seen, revision=excluded.revision, source=excluded.source,
                title=excluded.title, body=excluded.body",
                params![root, n.origin, n.upstream, n.source, n.title, body],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}
