use super::*;
use std::fs;

fn fixture() -> (tempfile::TempDir, Sources, HistoryStore) {
    let dir = tempfile::tempdir().unwrap();
    let sources = Sources {
        selection: None,
        claude: dir.path().join("claude"),
        codex: dir.path().join("codex"),
    };
    fs::create_dir_all(sources.claude.join("projects/-repo/memory")).unwrap();
    fs::create_dir_all(sources.codex.join("memories")).unwrap();
    (dir, sources, HistoryStore::open_in_memory().unwrap())
}

#[test]
fn approvals_are_scoped_versioned_and_reversible() {
    let (_dir, sources, store) = fixture();
    let file = sources.claude.join("projects/-repo/memory/compiler.md");
    fs::write(&file, "---\nname: Build rules\n---\nRebuild the compiler").unwrap();
    let index = sources.codex.join("memories/MEMORY.md");
    fs::write(
        &index,
        "# Task Group: First\nprivate a\n# Task Group: Second\nprivate b",
    )
    .unwrap();
    fs::write(
        sources.codex.join("memories/raw_memories.md"),
        "private raw",
    )
    .unwrap();
    let scan = || store.scan_sources("/repo", &sources);
    let inbox = scan().unwrap();
    assert_eq!(inbox.available.len(), 3);
    assert!(inbox
        .available
        .iter()
        .all(|n| !n.body.contains("private raw")));
    assert_eq!(
        inbox
            .available
            .iter()
            .filter(|n| n.body.contains("private a"))
            .count(),
        1
    );
    let review = &inbox.available;
    let note = review.iter().find(|n| n.source == "Claude").unwrap();
    let versions = inbox.pending();
    assert_eq!(versions.len(), 3);
    assert!(store.project_memories("/repo").unwrap().is_empty());
    store
        .apply_sources(
            "/repo",
            &sources,
            std::slice::from_ref(&note.revision),
            &versions,
            &[],
        )
        .unwrap();
    assert!(scan().unwrap().pending().is_empty());
    assert_eq!(scan().unwrap().available.len(), 2);
    assert!(store.project_memories("/elsewhere").unwrap().is_empty());
    let saved = store.project_memories("/repo").unwrap();
    assert_eq!(saved.len(), 1);
    assert!(saved[0].body.contains("Rebuild"));
    fs::write(&file, "New compiler guidance").unwrap();
    let changes = scan().unwrap();
    assert_eq!(changes.pending().len(), 1);
    assert!(changes.available.iter().any(|n| n.update));
    store
        .apply_sources("/repo", &sources, &changes.pending(), &[], &[])
        .unwrap();
    assert_eq!(
        store.project_memories("/repo").unwrap()[0].body,
        "New compiler guidance"
    );
    assert!(store
        .apply_sources("/repo", &sources, &[], &[], &[saved[0].revision.clone()])
        .is_err());
    store
        .apply_sources(
            "/repo",
            &sources,
            &[],
            &[],
            &[scan().unwrap().saved[0].revision.clone()],
        )
        .unwrap();
    assert!(store.project_memories("/repo").unwrap().is_empty());
    assert!(scan().unwrap().pending().is_empty());
    assert_eq!(fs::read_to_string(file).unwrap(), "New compiler guidance");
}

#[test]
fn a_changed_review_invalidates_the_entire_selection() {
    let (_dir, sources, store) = fixture();
    let file = sources.codex.join("memories/memory_summary.md");
    fs::write(&file, "## preferences\nfirst\n## projects\nsecond").unwrap();
    let selected = store.scan_sources("/repo", &sources).unwrap().pending();
    assert_eq!(selected.len(), 2);
    fs::write(file, "## preferences\nfirst\n## projects\nNEW").unwrap();
    let error = store
        .apply_sources("/repo", &sources, &selected, &[], &[])
        .unwrap_err();
    assert!(error.to_string().contains("review"));
    assert!(store.project_memories("/repo").unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn skips_links_foreign_projects_and_oversize_notes() {
    use std::os::unix::fs::symlink;
    let (dir, sources, store) = fixture();
    let memory = sources.claude.join("projects/-repo/memory");
    let foreign = dir.path().join("private");
    fs::write(&foreign, "secret").unwrap();
    symlink(&foreign, memory.join("linked.md")).unwrap();
    fs::write(memory.join("huge.md"), vec![b'a'; 2 * 1024 * 1024 + 1]).unwrap();
    symlink(&memory, sources.claude.join("projects/-other")).unwrap();
    fs::write(memory.join("valid.md"), "ok").unwrap();
    let scan = store.scan_sources("/repo", &sources).unwrap();
    assert_eq!(scan.available.len(), 1);
    assert_eq!(scan.available[0].body, "ok");
    assert!(!scan.warnings.is_empty());
    assert!(store
        .scan_sources("/other", &sources)
        .unwrap()
        .available
        .is_empty());
}

#[test]
fn skipping_keeps_only_fingerprints_and_new_versions_are_listed_first() {
    let (_dir, sources, store) = fixture();
    let file = sources.codex.join("memories/MEMORY.md");
    fs::write(&file, "# Private heading\nprivate body").unwrap();
    let inbox = store.scan_sources("/repo", &sources).unwrap();
    let pending = inbox.pending();
    let notification = serde_json::to_string(&inbox.notification()).unwrap();
    assert!(!notification.contains("Private") && !notification.contains("private"));
    store
        .apply_sources("/repo", &sources, &[], &pending, &[])
        .unwrap();
    let origin: String = store
        .lock()
        .unwrap()
        .query_row(
            "SELECT origin FROM project_memories WHERE title IS NULL AND body IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!origin.contains("Private"));
    fs::write(file, "# Private heading\nprivate body\n# New section\nnew").unwrap();
    let inbox = store.scan_sources("/repo", &sources).unwrap();
    assert_eq!(inbox.available[0].title, "New section");
    assert!(inbox.available[1].dismissed);
}

#[test]
fn a_single_codex_index_cannot_bypass_the_note_count_limit() {
    let (_dir, sources, store) = fixture();
    fs::write(
        sources.codex.join("memories/MEMORY.md"),
        "# Same heading\nbody\n".repeat(1001),
    )
    .unwrap();
    let inbox = store.scan_sources("/repo", &sources).unwrap();
    assert_eq!(inbox.available.len(), 1000);
    assert!(!inbox.warnings.is_empty());
}

#[test]
fn a_local_edit_survives_rescans_and_compares_against_the_next_source() {
    let (_dir, sources, store) = fixture();
    let file = sources.claude.join("projects/-repo/memory/build.md");
    fs::write(&file, "# Tests\nUse the old runner").unwrap();
    let scan = || store.scan_sources("/repo", &sources).unwrap();
    let ids = scan().pending();
    let edits = HashMap::from([(ids[0].clone(), "Use the project runner".into())]);
    store
        .apply_copies("/repo", &sources, &ids, &[], &[], &edits)
        .unwrap();
    let after = scan();
    assert!(after.available.is_empty());
    let saved = &after.saved[0];
    assert_eq!(saved.body, "Use the project runner");
    assert_ne!(saved.revision, ids[0]);
    fs::write(&file, "# Tests\nRun nextest").unwrap();
    let update = scan();
    let patch = update.available[0].changes.as_deref().unwrap();
    assert!(patch.contains("-Use the project runner") && patch.contains("+Run nextest"));
    let edits = HashMap::from([(saved.revision.clone(), "Latest personal version".into())]);
    store
        .apply_copies("/repo", &sources, &[], &[], &[], &edits)
        .unwrap();
    assert!(store
        .apply_copies(
            "/repo",
            &sources,
            &update.pending(),
            &[],
            &[],
            &HashMap::new()
        )
        .is_err());
    assert!(store
        .apply_copies("/repo", &sources, &[], &[], &[], &edits)
        .is_err());
    assert_eq!(scan().saved[0].body, "Latest personal version");
    assert_eq!(fs::read_to_string(file).unwrap(), "# Tests\nRun nextest");
}

#[test]
fn inventory_counts_a_saved_copy_and_its_update_once_and_includes_skips() {
    let (_dir, sources, store) = fixture();
    let claude = sources.claude.join("projects/-repo/memory");
    fs::write(claude.join("build.md"), "First build instructions").unwrap();
    fs::write(claude.join("lint.md"), "Lint instructions").unwrap();
    fs::write(
        sources.codex.join("memories/MEMORY.md"),
        "# Earlier\nSkipped",
    )
    .unwrap();
    let scan = || store.scan_sources("/repo", &sources).unwrap();
    let initial = scan().pending();
    store
        .apply_sources("/repo", &sources, &initial[..2], &initial, &[])
        .unwrap();
    fs::write(claude.join("build.md"), "New build instructions").unwrap();
    fs::write(claude.join("test.md"), "Test instructions").unwrap();
    let inbox = scan();
    let counts = inbox.counts();
    assert_eq!((counts.total(), counts.claude, counts.codex), (4, 3, 1));
    assert_eq!(
        (
            counts.saved,
            counts.additions,
            counts.updates,
            counts.skipped
        ),
        (2, 2, 1, 1)
    );
    assert_eq!(inbox.pending().len(), 2);
    let all = inbox.sync_revisions();
    assert_eq!(all.len(), 3);
    store
        .apply_sources("/repo", &sources, &all, &inbox.pending(), &[])
        .unwrap();
    let synced = scan();
    assert_eq!(synced.counts().total(), 4);
    assert_eq!(synced.saved.len(), 4);
    assert!(synced.available.is_empty());
}

#[test]
fn native_notes_survive_restart_respect_scope_and_undo_only_the_current_revision() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("db");
    let store = HistoryStore::open(&db).unwrap();
    let add = store
        .remember("/repo", false, Some("test runner"), "Run npm test")
        .unwrap()
        .unwrap();
    assert!(store
        .remember("/repo", false, None, "  run  npm TEST ")
        .unwrap()
        .is_none());
    let update = store
        .remember("/repo", false, Some("test runner"), "Run pnpm test")
        .unwrap()
        .unwrap();
    assert!(update.updated);
    store
        .remember("/repo", true, None, "Short answers")
        .unwrap();
    drop(store);
    let store = HistoryStore::open(&db).unwrap();
    assert_eq!(store.project_memories("/other").unwrap().len(), 1);
    assert!(store.undo_memory("/repo", &add.revision).is_err());
    assert!(store.undo_memory("/other", &update.revision).is_err());
    store.undo_memory("/repo", &update.revision).unwrap();
    let notes = store.project_memories("/repo").unwrap();
    assert_eq!(notes.len(), 2);
    let saved = notes.iter().find(|n| n.body == "Run npm test").unwrap();
    assert_ne!(saved.revision, add.revision);
    assert!(store.undo_memory("/repo", &update.revision).is_err());
}

#[test]
fn native_notes_use_the_existing_editor_and_forget_revokes_undo() {
    let (_dir, sources, store) = fixture();
    let first = store
        .remember("/repo", false, None, "Use pnpm")
        .unwrap()
        .unwrap();
    let edits = HashMap::from([(first.revision.clone(), "Use bun".to_string())]);
    store
        .apply_copies("/repo", &sources, &[], &[], &[], &edits)
        .unwrap();
    let inbox = store.scan_sources("/repo", &sources).unwrap();
    assert_eq!(inbox.saved[0].body, "Use bun");
    assert!(store
        .apply_copies("/repo", &sources, &[], &[], &[], &edits)
        .is_err());
    let id = &inbox.saved[0].revision;
    store
        .apply_sources("/repo", &sources, &[], &[], std::slice::from_ref(id))
        .unwrap();
    assert!(store.undo_memory("/repo", id).is_err());
    assert!(store.project_memories("/repo").unwrap().is_empty());
    assert_eq!(store.memory_mode("/repo").unwrap(), MemoryMode::Auto);
    store.set_memory_mode("/repo", MemoryMode::Off).unwrap();
    assert_eq!(store.memory_mode("/repo").unwrap(), MemoryMode::Off);
    assert_eq!(store.memory_mode("/other").unwrap(), MemoryMode::Auto);
}

#[test]
fn worktree_sharing_needs_a_matching_git_backlink() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let linked = base.join("linked");
    let metadata = base.join("main/.git/worktrees/linked");
    fs::create_dir_all(&metadata).unwrap();
    fs::create_dir(&linked).unwrap();
    fs::write(
        linked.join(".git"),
        format!("gitdir: {}", metadata.display()),
    )
    .unwrap();
    fs::write(metadata.join("commondir"), "../..\n").unwrap();
    let root = linked.to_str().unwrap();
    assert_eq!(repository_root(root), root);
    fs::write(
        metadata.join("gitdir"),
        linked.join(".git").to_str().unwrap(),
    )
    .unwrap();
    assert_eq!(repository_root(root), base.join("main").to_str().unwrap());
}

#[test]
fn portable_copies_round_trip_both_sources_and_revalidate_before_import() {
    let (dir, _, store) = fixture();
    let out = dir.path().join("export");
    let a = dir.path().canonicalize().unwrap();
    let root = a.to_str().unwrap();
    store.remember(root, false, None, "Use pnpm").unwrap();
    store
        .remember(root, false, None, "Tests require Redis")
        .unwrap();
    store.remember(root, true, None, "Personal only").unwrap();
    assert_eq!(store.export_memories(&a, &out).unwrap(), 2);
    assert!(store.export_memories(&a, &out).is_err());
    for source in [MemorySource::Claude, MemorySource::Codex] {
        let base = out.join(source.name().to_lowercase());
        let b = dir.path().join(format!("destination-{}", source.name()));
        fs::create_dir(&b).unwrap();
        let scan = || store.import_inbox(&b, source, Some(base.clone())).unwrap();
        let inbox = scan();
        assert_eq!(inbox.available.len(), 2);
        assert!(!inbox
            .available
            .iter()
            .any(|n| n.body.contains("Personal only")));
        let picked = inbox.sync_revisions();
        store
            .import_copies(&b, &inbox, &picked, &HashMap::new())
            .unwrap();
        assert!(scan().available.is_empty());
        let file = base.join(if source == MemorySource::Claude {
            "0001.md"
        } else {
            "MEMORY.md"
        });
        let text = fs::read_to_string(&file).unwrap();
        fs::write(&file, format!("{text}\nFirst change")).unwrap();
        let preview = scan();
        assert_eq!(preview.pending().len(), 1);
        fs::write(file, format!("{text}\nChanged again")).unwrap();
        assert!(store
            .import_copies(&b, &preview, &preview.pending(), &HashMap::new())
            .is_err());
    }
}
#[test]
fn codex_headings_inside_fenced_examples_do_not_split_a_memory() {
    let (_dir, sources, store) = fixture();
    fs::write(
        sources.codex.join("memories/MEMORY.md"),
        "# Task Group: build\n```sh\n# A comment\ncargo build\n```\n# Task Group: lint\nRun clippy",
    )
    .unwrap();
    let inbox = store.scan_sources("/repo", &sources).unwrap();
    assert_eq!(inbox.available.len(), 2);
    assert!(inbox.available[0].body.contains("# A comment"));
}

#[test]
fn edits_are_new_saves_and_a_later_add_does_not_replace_an_edited_note() {
    let (_dir, sources, store) = fixture();
    let first = store
        .remember("/repo", false, None, "Original")
        .unwrap()
        .unwrap();
    store.remember("/repo", false, None, "Unrelated").unwrap();
    let edits = HashMap::from([(first.revision, "Changed".to_owned())]);
    store
        .apply_copies("/repo", &sources, &[], &[], &[], &edits)
        .unwrap();
    let latest = store.last_memory_change("/repo").unwrap().unwrap();
    let saved = store.project_memories("/repo").unwrap();
    assert_eq!(
        saved.iter().find(|n| n.revision == latest).unwrap().body,
        "Changed"
    );
    store.remember("/repo", false, None, "Original").unwrap();
    assert_eq!(store.project_memories("/repo").unwrap().len(), 3);
}

#[test]
fn ordinary_words_are_allowed_but_credentials_are_blocked() {
    let store = HistoryStore::open_in_memory().unwrap();
    for text in ["Use the task-runner", "Use a Slovakia locale"] {
        store.remember("/repo", false, None, text).unwrap();
    }
    for text in [
        "my password=123",
        "key is sk-test",
        "AKIAEXAMPLE123456789",
        "access token ABC",
    ] {
        assert!(matches!(
            store.remember("/repo", false, None, text),
            Err(HistoryError::UnsafeMemory)
        ));
    }
}

#[test]
fn portable_index_keeps_shell_comments_and_sections_intact() {
    let (dir, _, store) = fixture();
    let root = dir.path().canonicalize().unwrap();
    let out = root.join("copies");
    for note in [
        "Deploy steps",
        "Build steps\n```sh\n# keep this comment\nmake",
    ] {
        store
            .remember(root.to_str().unwrap(), false, None, note)
            .unwrap();
    }
    store.export_memories(&root, &out).unwrap();
    let inbox = store
        .import_inbox(&root, MemorySource::Codex, Some(out.join("codex")))
        .unwrap();
    assert_eq!(inbox.available.len(), 2);
    assert!(inbox
        .available
        .iter()
        .any(|n| n.body.contains("\n# keep this comment\n")));
}

#[test]
fn choosing_one_source_skips_the_other_folder_and_keeps_the_same_revision() {
    let (_dir, mut sources, store) = fixture();
    fs::write(sources.codex.join("memories/MEMORY.md"), "# Shared").unwrap();
    fs::write(sources.claude.join("projects/-repo/memory/note.md"), [0xff]).unwrap();
    let all = store.scan_sources("/repo", &sources).unwrap();
    assert_eq!(all.warnings.len(), 1);
    sources.selection = Some(portable::Selection {
        source: MemorySource::Codex,
        path: None,
    });
    let one = store.scan_sources("/repo", &sources).unwrap();
    assert!(one.warnings.is_empty());
    assert_eq!(one.pending(), all.pending());
}
