//! A fingerprint of a workspace's uncommitted changes: how a host that
//! reviews unasked tells whether a turn changed anything.
//!
//! It hashes the changed files themselves, not a diff. The review's own diff
//! is cut to a budget and leaves untracked files out, so an edit past the cut
//! or a brand-new file would look like no change at all.

use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Files past this size are fingerprinted by length and modification time.
/// Reading every byte of a stray dataset around each turn would be felt, and
/// the cheaper check errs toward one review too many.
const MAX_HASHED_BYTES: u64 = 16 * 1024 * 1024;

/// Plans are written to be read, not reviewed: saving one is not a change.
const PLANS_DIR: &str = ".oxen-harness/plans/";

/// Fingerprint every uncommitted change in `root`'s repository: staged,
/// unstaged and untracked, ignored files left out. Staging a change without
/// editing it keeps the fingerprint. `Err` when git can't answer, as in a
/// directory that isn't a repository.
pub fn tree_fingerprint(root: &Path) -> Result<u64, String> {
    let top = harness_core::git::capture(root, &["rev-parse", "--show-toplevel"])?;
    let top = PathBuf::from(top.trim_end_matches(['\n', '\r']));
    // No optional locks: this must not get in the way of a git command the
    // user or a background task is running.
    let status = harness_core::git::capture_bytes(
        root,
        &[
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
        ],
    )?;
    // Each entry is `XY path`. The path alone goes in: X and Y say what is
    // staged, which is not an edit.
    let mut paths: Vec<&[u8]> = status
        .split(|b| *b == 0)
        .filter_map(|entry| entry.get(3..))
        .filter(|path| !path.is_empty() && !is_plan(path))
        .collect();
    paths.sort_unstable();
    let mut hasher = DefaultHasher::new();
    for path in paths {
        write_field(&mut hasher, path);
        hash_file(&mut hasher, &top.join(to_path(path)));
    }
    Ok(hasher.finish())
}

fn is_plan(path: &[u8]) -> bool {
    let path = String::from_utf8_lossy(path);
    path.starts_with(PLANS_DIR) || path.contains(&format!("/{PLANS_DIR}"))
}

#[cfg(unix)]
fn to_path(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
}

#[cfg(not(unix))]
fn to_path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
}

/// Length first, so two adjacent fields can't run together.
fn write_field(hasher: &mut DefaultHasher, bytes: &[u8]) {
    hasher.write_usize(bytes.len());
    hasher.write(bytes);
}

fn hash_file(hasher: &mut DefaultHasher, path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        // Deleted.
        hasher.write_u8(0);
        return;
    };
    if meta.is_symlink() {
        hasher.write_u8(1);
        if let Ok(target) = std::fs::read_link(path) {
            write_field(hasher, target.as_os_str().as_encoded_bytes());
        }
        return;
    }
    if !meta.is_file() {
        // A nested repository or submodule: git reports it as one entry.
        hasher.write_u8(2);
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        hasher.write_u32(meta.permissions().mode() & 0o111);
    }
    hasher.write_u64(meta.len());
    if meta.len() <= MAX_HASHED_BYTES && hash_contents(hasher, path).is_ok() {
        return;
    }
    // Too big, or unreadable: the timestamp still moves when it is written.
    let modified = meta
        .modified()
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok());
    hasher.write_u8(3);
    hasher.write_u128(modified.map_or(0, |at| at.as_nanos()));
}

fn hash_contents(hasher: &mut DefaultHasher, path: &Path) -> std::io::Result<()> {
    let mut file = std::fs::File::open(path)?;
    let mut buf = [0u8; 64 * 1024];
    loop {
        match file.read(&mut buf)? {
            0 => return Ok(()),
            n => hasher.write(&buf[..n]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(root: &Path, args: &[&str]) -> bool {
        std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .is_ok_and(|out| out.status.success())
    }

    /// A repository with `a.rs` committed; `None` without git.
    fn repo() -> Option<tempfile::TempDir> {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("a.rs"), "fn main() {}\n").unwrap();
        (git(root, &["init", "-q"])
            && git(root, &["config", "user.email", "t@example.com"])
            && git(root, &["config", "user.name", "t"])
            && git(root, &["add", "."])
            && git(root, &["commit", "-qm", "init"]))
        .then_some(dir)
    }

    #[test]
    fn a_new_file_and_every_edit_to_it_are_changes() {
        let Some(dir) = repo() else { return };
        let root = dir.path();
        let clean = tree_fingerprint(root).unwrap();

        std::fs::write(root.join("new file.rs"), "one").unwrap();
        let created = tree_fingerprint(root).unwrap();
        assert_ne!(created, clean);
        std::fs::write(root.join("new file.rs"), "two").unwrap();
        let edited = tree_fingerprint(root).unwrap();
        assert_ne!(edited, created);

        // Staging it is not an edit; removing it is back to clean.
        assert!(git(root, &["add", "."]));
        assert_eq!(tree_fingerprint(root).unwrap(), edited);
        assert!(git(root, &["rm", "-qf", "new file.rs"]));
        assert_eq!(tree_fingerprint(root).unwrap(), clean);

        std::fs::remove_file(root.join("a.rs")).unwrap();
        assert_ne!(tree_fingerprint(root).unwrap(), clean);
    }

    #[test]
    fn an_edit_past_the_reviews_diff_budget_is_a_change() {
        let Some(dir) = repo() else { return };
        let root = dir.path();
        // Far longer than any captured diff keeps, changed in the middle.
        let mut lines = vec!["let x = 1; // padding padding padding padding"; 8_000];
        std::fs::write(root.join("a.rs"), lines.join("\n")).unwrap();
        let before = tree_fingerprint(root).unwrap();
        lines[4_000] = "let x = 2; // padding padding padding padding";
        std::fs::write(root.join("a.rs"), lines.join("\n")).unwrap();
        assert_ne!(tree_fingerprint(root).unwrap(), before);
    }

    #[test]
    fn a_workspace_inside_the_repository_reads_the_same_files() {
        let Some(dir) = repo() else { return };
        let sub = dir.path().join("crates/x");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("lib.rs"), "one").unwrap();
        let before = tree_fingerprint(&sub).unwrap();
        std::fs::write(sub.join("lib.rs"), "two").unwrap();
        assert_ne!(tree_fingerprint(&sub).unwrap(), before);
    }

    #[test]
    fn saving_a_plan_is_not_a_change_and_no_repository_is_an_error() {
        let Some(dir) = repo() else { return };
        let root = dir.path();
        let clean = tree_fingerprint(root).unwrap();
        let plans = root.join(PLANS_DIR);
        std::fs::create_dir_all(&plans).unwrap();
        std::fs::write(plans.join("cache.md"), "# plan").unwrap();
        assert_eq!(tree_fingerprint(root).unwrap(), clean);

        let bare = tempfile::tempdir().unwrap();
        assert!(tree_fingerprint(bare.path()).is_err());
    }
}
