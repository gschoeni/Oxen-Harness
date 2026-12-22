//! Durable native notes. Every save receives a new revision and a new row
//! number so recency, stale edit checks and Undo agree after a correction.
use super::{fingerprint, Note};
use crate::{HistoryError, HistoryStore};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub fn memory_sensitive(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    [
        "password ",
        "password=",
        "password:",
        "access token",
        "api key",
        "api_key",
        "secret key",
        "bearer ",
        "sk_live_",
        "private key",
        "gho_",
        "xoxp-",
        "-----begin ",
        "ghp_",
        "github_pat_",
        "xoxb-",
    ]
    .iter()
    .any(|s| text.contains(s))
        || text
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .any(|word| word.starts_with("sk-") || (word.starts_with("akia") && word.len() >= 20))
        || text.lines().any(|line| {
            let Some((name, value)) = line.split_once(['=', ':']) else {
                return false;
            };
            [
                "api_key", "api-key", "apikey", "password", "secret", "token",
            ]
            .iter()
            .any(|s| name.trim_end().ends_with(s))
                && value.trim().len() >= 6
        })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryMode {
    Off,
    Manual,
    #[default]
    Auto,
    Assisted,
}

#[derive(Debug, Serialize)]
pub struct MemoryChange {
    pub revision: String,
    pub updated: bool,
}

// A .git file alone can point anywhere. Only accept a regular Git worktree
// with a backlink from the main checkout. Unrecognized layouts stay isolated.
fn linked_main(root: &Path) -> Option<String> {
    fn pointer(path: &Path) -> Option<String> {
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > 8192 {
            return None;
        }
        std::fs::read_to_string(path)
            .ok()
            .map(|s| s.trim().to_owned())
    }
    let file = root.join(".git");
    let entry = pointer(&file)?;
    let git = root
        .join(entry.strip_prefix("gitdir: ")?)
        .canonicalize()
        .ok()?;
    let trees = git.parent()?;
    let common = trees.parent()?;
    if trees.file_name()? != "worktrees"
        || common.file_name()? != ".git"
        || pointer(&git.join("commondir"))? != "../.."
        || git
            .join(pointer(&git.join("gitdir"))?)
            .canonicalize()
            .ok()?
            != file
    {
        return None;
    }
    Some(common.parent()?.to_str()?.to_owned())
}

pub fn repository_root(root: &str) -> String {
    linked_main(Path::new(root)).unwrap_or_else(|| root.to_owned())
}

fn valid(body: &str) -> Result<(), HistoryError> {
    if body.trim().is_empty() || body.len() > 4096 || body.contains('\0') || memory_sensitive(body)
    {
        return Err(HistoryError::UnsafeMemory);
    }
    Ok(())
}

fn normalized(body: &str) -> String {
    body.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches('.')
        .to_lowercase()
}

pub(super) fn is_native(note: &Note) -> bool {
    note.origin.starts_with("native:")
}

pub(super) fn append(
    conn: &Connection,
    root: &str,
    notes: &mut Vec<Note>,
) -> Result<(), HistoryError> {
    let mut stmt = conn.prepare(
        "SELECT owner,revision,body FROM native_memories WHERE owner IN (?, '') ORDER BY id DESC",
    )?;
    let rows = stmt.query_map([repository_root(root)], |r| {
        let owner: String = r.get(0)?;
        let revision: String = r.get(1)?;
        let body: String = r.get(2)?;
        Ok(Note {
            origin: format!("native:{revision}"),
            upstream: revision.clone(),
            revision,
            source: if owner.is_empty() { "Personal" } else { "Oxen" }.into(),
            title: body.lines().next().unwrap_or("").chars().take(72).collect(),
            body,
            changes: None,
            update: false,
            dismissed: false,
        })
    })?;
    for row in rows {
        notes.push(row?);
    }
    Ok(())
}

pub(super) fn edit(
    conn: &Connection,
    root: &str,
    revision: &str,
    body: &str,
) -> Result<String, HistoryError> {
    valid(body)?;
    let new = uuid::Uuid::new_v4().to_string();
    let changed = conn.execute(
        "INSERT OR REPLACE INTO native_memories(owner, slot, revision, body, previous, undo_for)
         SELECT owner, slot, ?, ?, body, ? FROM native_memories
         WHERE revision = ? AND owner IN (?, '')",
        params![new, body, root, revision, repository_root(root)],
    )?;
    if changed != 1 {
        return Err(HistoryError::StaleMemory);
    }
    Ok(new)
}

impl HistoryStore {
    pub fn correct_project_memory(
        &self,
        root: &str,
        revision: &str,
        body: &str,
    ) -> Result<(), HistoryError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM native_memories WHERE revision=? AND owner=?)",
            params![revision, repository_root(root)],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(HistoryError::StaleMemory);
        }
        edit(&tx, root, revision, body)?;
        tx.commit()?;
        Ok(())
    }

    pub fn memory_mode(&self, root: &str) -> Result<MemoryMode, HistoryError> {
        Ok(match self.meta_get_i64(&format!("memory_mode:{root}"))? {
            Some(0) => MemoryMode::Off,
            Some(1) => MemoryMode::Manual,
            Some(3) => MemoryMode::Assisted,
            _ => MemoryMode::Auto,
        })
    }

    pub fn set_memory_mode(&self, root: &str, mode: MemoryMode) -> Result<(), HistoryError> {
        self.meta_set_i64(
            &format!("memory_mode:{root}"),
            match mode {
                MemoryMode::Off => 0,
                MemoryMode::Manual => 1,
                MemoryMode::Auto => 2,
                MemoryMode::Assisted => 3,
            },
        )
    }

    pub fn last_memory_change(&self, root: &str) -> Result<Option<String>, HistoryError> {
        Ok(self
            .lock()?
            .query_row(
                "SELECT revision FROM native_memories
             WHERE undo_for = ? AND owner IN (?, '') ORDER BY id DESC LIMIT 1",
                params![root, repository_root(root)],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Named facts replace the previous value for that subject. Unnamed
    /// statements only merge when their normalized text matches exactly.
    pub fn remember(
        &self,
        root: &str,
        personal: bool,
        subject: Option<&str>,
        body: &str,
    ) -> Result<Option<MemoryChange>, HistoryError> {
        let body = body.trim();
        valid(body)?;
        let owner = if personal {
            String::new()
        } else {
            repository_root(root)
        };
        let text = normalized(body);
        let revision = uuid::Uuid::new_v4().to_string();
        let slot = match subject.filter(|s| !s.trim().is_empty()) {
            Some(label) => format!("topic:{}", fingerprint(&normalized(label))),
            // An edit may change the original text. A stable opaque slot
            // lets the user save that original again as a separate note.
            None => revision.clone(),
        };
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let mut previous = None;
        {
            let mut stmt = tx.prepare("SELECT slot,body FROM native_memories WHERE owner=?")?;
            let mut rows = stmt.query([&owner])?;
            while let Some(row) = rows.next()? {
                let old: String = row.get(1)?;
                if normalized(&old) == text {
                    return Ok(None);
                }
                if row.get::<_, String>(0)? == slot {
                    previous = Some(old);
                }
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO native_memories(owner, slot, revision, body, previous, undo_for)
             VALUES(?, ?, ?, ?, ?, ?)",
            params![owner, slot, revision, body, previous, root],
        )?;
        tx.commit()?;
        Ok(Some(MemoryChange {
            revision,
            updated: previous.is_some(),
        }))
    }

    pub fn undo_memory(&self, root: &str, revision: &str) -> Result<(), HistoryError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let previous: Option<String> = tx
            .query_row(
                "SELECT previous FROM native_memories
             WHERE revision = ? AND undo_for = ? AND owner IN (?, '')",
                params![revision, root, repository_root(root)],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(HistoryError::StaleMemory)?;
        if let Some(old) = previous {
            tx.execute(
                "UPDATE native_memories SET body = ?, previous = NULL, undo_for = NULL, revision = ?
                 WHERE revision = ?",
                params![old, uuid::Uuid::new_v4().to_string(), revision],
            )?;
        } else {
            tx.execute("DELETE FROM native_memories WHERE revision=?", [revision])?;
        }
        tx.commit()?;
        Ok(())
    }
}
