//! User-approved local snapshots. Discovery never changes the library.
//! A revision binds the approval to the exact source, project and preview.
use std::collections::HashMap;
use std::path::Path;

use rusqlite::params;
use serde::Serialize;

use crate::{HistoryError, HistoryStore};
use sources::Sources;

mod sources;
#[cfg(test)]
mod tests;

#[derive(Debug, Serialize)]
pub struct Note {
    #[serde(skip)]
    origin: String,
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
}

impl Inbox {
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
        self.available.retain(|n| !n.dismissed);
        for n in &mut self.available {
            n.title.clear();
            n.body.clear();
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

    pub fn review_memories(
        &self,
        root: &Path,
        import: &[String],
        seen: &[String],
        forget: &[String],
    ) -> Result<(), HistoryError> {
        self.apply_sources(&workspace(root)?, &Sources::local()?, import, seen, forget)
    }

    /// The agent already holds a canonical workspace. Never read another
    /// application's files on a model turn.
    pub fn project_memories(&self, root: &str) -> Result<Vec<Note>, HistoryError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT origin, revision, source, title, body FROM project_memories
            WHERE workspace=? AND revision IS NOT NULL ORDER BY source,title,origin",
        )?;
        let notes = stmt.query_map([root], |row| {
            Ok(Note {
                origin: row.get(0)?,
                revision: row.get(1)?,
                source: row.get(2)?,
                title: row.get(3)?,
                body: row.get(4)?,
                update: false,
                dismissed: false,
            })
        })?;
        Ok(notes.collect::<Result<_, _>>()?)
    }

    fn scan_sources(&self, root: &str, sources: &Sources) -> Result<Inbox, HistoryError> {
        let mut inbox = sources.scan(root);
        inbox.saved = self.project_memories(root)?;
        let conn = self.lock()?;
        let mut stmt =
            conn.prepare("SELECT origin, seen, revision FROM project_memories WHERE workspace=?")?;
        let versions = stmt
            .query_map([root], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    (r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?),
                ))
            })?
            .collect::<Result<HashMap<_, _>, _>>()?;
        inbox.available.retain_mut(|n| {
            let Some((seen, saved)) = versions.get(&n.origin) else {
                return true;
            };
            n.dismissed = seen == &n.revision;
            n.update = saved.is_some();
            saved.as_ref() != Some(&n.revision)
        });
        inbox.available.sort_by_key(|n| n.dismissed);
        Ok(inbox)
    }

    fn apply_sources(
        &self,
        root: &str,
        sources: &Sources,
        import: &[String],
        seen: &[String],
        forget: &[String],
    ) -> Result<(), HistoryError> {
        let notes = if import.is_empty() && seen.is_empty() {
            Vec::new()
        } else {
            sources.scan(root).available
        };
        let by_revision: HashMap<_, _> = notes.iter().map(|note| (&note.revision, note)).collect();
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        for revision in forget {
            if tx.execute(
                "UPDATE project_memories SET revision=NULL, source=NULL,title=NULL,body=NULL
                WHERE workspace=? AND revision=?",
                params![root, revision],
            )? != 1
            {
                return Err(HistoryError::StaleMemory);
            }
        }
        for revision in seen {
            let n = by_revision.get(revision).ok_or(HistoryError::StaleMemory)?;
            tx.execute(
                "INSERT INTO project_memories(workspace,origin,seen) VALUES (?,?,?)
                ON CONFLICT(workspace,origin) DO UPDATE SET seen=excluded.seen",
                params![root, n.origin, revision],
            )?;
        }
        for revision in import {
            let n = by_revision.get(revision).ok_or(HistoryError::StaleMemory)?;
            tx.execute(
                "INSERT INTO project_memories(workspace,origin,seen,revision,source,title,body)
                VALUES (?1,?2,?3,?3,?4,?5,?6) ON CONFLICT(workspace,origin) DO UPDATE SET
                seen=excluded.seen, revision=excluded.revision, source=excluded.source,
                title=excluded.title, body=excluded.body",
                params![root, n.origin, revision, n.source, n.title, n.body],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}
