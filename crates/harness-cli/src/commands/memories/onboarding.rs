//! The startup card only shows counts. Titles and contents stay in the review.
use std::io::{self, BufRead, Write};
use std::path::Path;

use anyhow::Result;
use crossterm::{
    event::{KeyCode, KeyEvent, KeyModifiers},
    terminal,
};
use harness_store::{memories::MemoryCounts, HistoryStore};

use super::{answer, safe};
use crate::{
    picker::{
        card::{card_rules, clear_block, draw_block, read_key},
        wrap_step, InputGuard,
    },
    theme::Ui,
    width::fit,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Choice {
    Review,
    Sync,
    Later,
    Skip,
}

const OPTIONS: [Choice; 4] = [Choice::Review, Choice::Sync, Choice::Later, Choice::Skip];

impl Choice {
    fn label(self, counts: &MemoryCounts) -> String {
        match self {
            Self::Review => "Review & choose".into(),
            Self::Sync => format!("Sync all {}", counts.additions + counts.updates),
            Self::Later => "Not now".into(),
            Self::Skip => "Skip these versions".into(),
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Review => "Browse and pick individual memories",
            Self::Sync => "Preview all changes before saving",
            Self::Later => "Ask again at the next new chat",
            Self::Skip => "Ask only when memories change",
        }
    }

    fn press(&mut self, key: KeyEvent) -> Option<Self> {
        use KeyCode::*;
        match key.code {
            Esc => Some(Self::Later),
            Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Some(Self::Later),
            _ if key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                None
            }
            Up | Down | Tab | BackTab => {
                let delta = if matches!(key.code, Up | BackTab) {
                    -1
                } else {
                    1
                };
                let i = OPTIONS.iter().position(|c| c == self)?;
                *self = OPTIONS[wrap_step(i, delta, OPTIONS.len())];
                None
            }
            Enter => Some(*self),
            Char('1' | 'r') => Some(Self::Review),
            Char('2' | 'a') => Some(Self::Sync),
            Char('3' | 'n') => Some(Self::Later),
            Char('4' | 's') => Some(Self::Skip),
            _ => None,
        }
    }
}

fn offer_key(root: &Path) -> String {
    format!("memory_sync_offered:{}", root.display())
}

fn should_offer(store: &HistoryStore, root: &Path, counts: &MemoryCounts) -> Result<bool> {
    // Offer the full collection once to people who dismissed the previous
    // prompt. Subsequent skips stay quiet until an upstream version changes.
    let available = counts.additions + counts.updates;
    Ok(available > counts.skipped
        || (available > 0 && store.meta_get_i64(&offer_key(root))?.is_none()))
}

fn total_label(counts: &MemoryCounts) -> String {
    match counts.total() {
        1 => "1 memory".into(),
        n => format!("{n} memories"),
    }
}

fn summary(counts: &MemoryCounts, width: usize) -> Vec<String> {
    let mut sources = format!("{} Claude · {} Codex", counts.claude, counts.codex);
    let native = counts.total().saturating_sub(counts.claude + counts.codex);
    if native > 0 {
        sources.push_str(&format!(" · {native} Oxen"));
    }
    let total = total_label(counts);
    let mut lines = if width < 48 || total.len() + sources.chars().count() + 9 > width {
        vec![total, sources]
    } else {
        vec![format!("{total} · {sources}")]
    };
    let updates = if counts.updates == 1 {
        "update"
    } else {
        "updates"
    };
    lines.push(format!(
        "{} saved · {} to add · {} {updates}",
        counts.saved, counts.additions, counts.updates
    ));
    if counts.skipped > 0 {
        lines.push(format!("Includes {} skipped earlier", counts.skipped));
    }
    lines
}

fn render(
    ui: &Ui,
    counts: &MemoryCounts,
    project: &str,
    active: Choice,
    width: usize,
    height: usize,
) -> Vec<String> {
    if width < 44 || height < 14 {
        return vec![fit(
            "Enlarge terminal · Esc for later",
            width.saturating_sub(1),
        )];
    }
    let header = fit(&format!("Memories · {project}"), width.min(104) - 12);
    let (top, bottom) = card_rules(ui, &header, width);
    let bar = format!("  {}", ui.accent("│"));
    let mut lines = vec![top];
    let roomy = height >= 17;
    if roomy {
        lines.push(bar.clone());
    }
    for (i, line) in summary(counts, width).iter().enumerate() {
        let text = if i == 0 {
            ui.strong(line)
        } else {
            ui.cream(line)
        };
        lines.push(format!("{bar}  {text}"));
    }
    lines.push(bar.clone());
    let inline = width >= 68;
    for (i, option) in OPTIONS.iter().enumerate() {
        let label = format!("{:<20}", option.label(counts));
        let (marker, label) = if *option == active {
            (ui.accent("❯"), ui.accent(&label))
        } else {
            (" ".into(), ui.cream(&label))
        };
        let hint = if inline {
            ui.dim(option.hint())
        } else {
            String::new()
        };
        lines.push(format!(
            "{bar}  {marker} {} {label}  {hint}",
            ui.dim(&format!("{}.", i + 1))
        ));
    }
    if !inline {
        lines.push(format!("{bar}  {}", ui.dim(active.hint())));
    }
    if roomy {
        lines.push(bar.clone());
    }
    lines.push(format!(
        "{bar}  {}",
        ui.dim("↑↓ Move   Enter Choose   Esc Later")
    ));
    lines.push(bottom);
    lines
}

fn select(ui: &Ui, counts: &MemoryCounts, root: &Path) -> io::Result<Choice> {
    let project = root
        .file_name()
        .unwrap_or(root.as_os_str())
        .to_string_lossy();
    let project = safe(&project).replace('\n', " ");
    let mut active = Choice::Review;
    let mut out = io::stdout();
    // Bracketed pastes arrive as one non-key event, even if the text
    // contains shortcuts followed by a confirmation.
    let _guard = InputGuard::enter()?;
    let mut prev = 0;
    loop {
        let (w, h) = terminal::size()?;
        let lines = render(ui, counts, &project, active, w.into(), h.into());
        prev = draw_block(&mut out, &lines, prev)?;
        let Some(key) = read_key()? else { continue };
        if let Some(choice) = active.press(key) {
            if choice == Choice::Later || (w >= 44 && h >= 14) {
                clear_block(&mut out, prev)?;
                return Ok(choice);
            }
        }
    }
}

fn plain(counts: &MemoryCounts, reader: &mut impl BufRead, out: &mut impl Write) -> Result<Choice> {
    writeln!(out, "\n{}", summary(counts, 0).join("\n"))?;
    for (i, option) in OPTIONS.iter().enumerate() {
        writeln!(
            out,
            "  {}. {} — {}",
            i + 1,
            option.label(counts),
            option.hint()
        )?;
    }
    let input = answer(reader, out, "Choose 1–4 or Enter for later")?;
    Ok(match input.as_str() {
        "1" | "r" | "review" | "y" | "yes" => Choice::Review,
        "2" | "a" | "all" | "sync" => Choice::Sync,
        "4" | "s" | "skip" => Choice::Skip,
        _ => Choice::Later,
    })
}

pub(super) fn offer(
    store: &HistoryStore,
    root: &Path,
    inbox: &super::Inbox,
    ui: &Ui,
    interactive: bool,
) -> Result<Choice> {
    let counts = inbox.counts();
    if !should_offer(store, root, &counts)? {
        if counts.total() > 0 {
            println!(
                "  {} · {} saved in this project · /memories",
                ui.accent(&total_label(&counts)),
                counts.saved
            );
        }
        return Ok(Choice::Later);
    }
    let choice = if interactive {
        select(ui, &counts, root)?
    } else {
        plain(&counts, &mut io::stdin().lock(), &mut io::stdout().lock())?
    };
    if choice != Choice::Later {
        store.meta_set_i64(&offer_key(root), 1)?;
    }
    if choice == Choice::Skip {
        store.review_memories(root, &[], &inbox.pending(), &[])?;
        println!("Skipped these versions. Reopen with /memories.");
    }
    Ok(choice)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::width::display_width;
    use crossterm::event::{KeyCode::*, KeyModifiers};

    fn press(choice: &mut Choice, key: KeyCode) -> Option<Choice> {
        choice.press(KeyEvent::new(key, KeyModifiers::NONE))
    }

    #[test]
    fn movement_and_cancel_never_confirm_sync_or_skip() {
        let mut active = Choice::Review;
        assert_eq!(press(&mut active, Up), None);
        assert_eq!(active, Choice::Skip);
        assert_eq!(press(&mut active, Esc), Some(Choice::Later));
        assert_eq!(press(&mut active, Tab), None);
        assert_eq!(active, Choice::Review);
        assert_eq!(press(&mut active, Down), None);
        assert_eq!(press(&mut active, Enter), Some(Choice::Sync));
        assert_eq!(press(&mut active, Char('r')), Some(Choice::Review));
        assert_eq!(press(&mut active, Char('s')), Some(Choice::Skip));
        assert_eq!(press(&mut active, Char('2')), Some(Choice::Sync));
        assert_eq!(press(&mut active, Char('y')), None);
        for shortcut in ['a', 's'] {
            assert_eq!(
                active.press(KeyEvent::new(Char(shortcut), KeyModifiers::CONTROL)),
                None
            );
        }
        assert_eq!(
            active.press(KeyEvent::new(Char('c'), KeyModifiers::CONTROL)),
            Some(Choice::Later)
        );
    }

    #[test]
    fn source_summary_counts_native_notes_too() {
        let counts = MemoryCounts {
            claude: 2,
            codex: 1,
            saved: 4,
            additions: 1,
            ..Default::default()
        };
        for width in [44, 80] {
            let lines = summary(&counts, width);
            assert!(lines.join(" ").contains("2 Oxen"));
            assert!(lines.iter().all(|line| display_width(line) < width));
        }
    }

    #[test]
    fn narrow_menu_preserves_large_counts_and_never_wraps_a_row() {
        let counts = MemoryCounts {
            claude: 1000,
            codex: 1000,
            saved: 1000,
            additions: 1000,
            skipped: 800,
            updates: 0,
        };
        let lines = render(&Ui::plain(), &counts, "repo", Choice::Sync, 44, 14);
        assert!(lines.len() < 14);
        assert!(lines.iter().all(|s| display_width(s) < 44), "{lines:?}");
        for part in [
            "2000 memories",
            "1000 Claude",
            "1000 Codex",
            "Sync all 1000",
        ] {
            assert!(lines.iter().any(|s| s.contains(part)));
        }
    }

    #[test]
    fn compact_and_wide_cards_show_the_whole_inventory_and_current_choice() {
        let counts = MemoryCounts {
            claude: 64,
            codex: 1,
            saved: 42,
            additions: 23,
            updates: 2,
            skipped: 19,
        };
        for (width, height) in [(44, 14), (56, 16), (80, 24), (132, 40)] {
            for active in OPTIONS {
                let lines = render(
                    &Ui::plain(),
                    &counts,
                    "開発".repeat(50).as_str(),
                    active,
                    width,
                    height,
                );
                assert!(lines.len() < height);
                assert!(
                    lines.iter().all(|line| display_width(line) < width),
                    "{lines:?}"
                );
                let text = lines.join("\n");
                for part in [
                    "65 memories",
                    "64 Claude",
                    "1 Codex",
                    "42 saved",
                    "23 to add",
                    "2 updates",
                    "19 skipped",
                    "Sync all 25",
                    "Enter",
                    "Esc",
                ] {
                    assert!(text.contains(part), "missing {part} in {text}");
                }
                let marked = lines.iter().filter(|s| s.contains('❯')).collect::<Vec<_>>();
                assert_eq!(marked.len(), 1);
                assert!(marked[0].contains(&active.label(&counts)));
            }
        }
    }

    #[test]
    fn skipped_only_projects_get_one_chance_to_sync_then_stay_quiet() {
        let db = HistoryStore::open_in_memory().unwrap();
        let root = Path::new("/project");
        let mut counts = MemoryCounts {
            saved: 3,
            ..Default::default()
        };
        assert!(!should_offer(&db, root, &counts).unwrap());
        counts.additions = 2;
        counts.skipped = 2;
        assert!(should_offer(&db, root, &counts).unwrap());
        db.meta_set_i64(&offer_key(root), 1).unwrap();
        assert!(!should_offer(&db, root, &counts).unwrap());
        assert!(should_offer(&db, Path::new("/other"), &counts).unwrap());
        counts.updates = 1;
        assert!(should_offer(&db, root, &counts).unwrap());
    }

    #[test]
    fn limited_terminals_still_offer_sync_and_default_to_later() {
        let counts = MemoryCounts {
            claude: 1,
            codex: 2,
            saved: 1,
            additions: 2,
            skipped: 2,
            ..Default::default()
        };
        for (input, choice) in [
            ("all\n", Choice::Sync),
            ("2\n", Choice::Sync),
            ("r\n", Choice::Review),
            ("s\n", Choice::Skip),
            ("\n", Choice::Later),
            ("", Choice::Later),
        ] {
            let mut out = Vec::new();
            assert_eq!(
                plain(&counts, &mut input.as_bytes(), &mut out).unwrap(),
                choice
            );
            let text = String::from_utf8(out).unwrap();
            assert!(text.contains("3 memories") && text.contains("Sync all 2"));
        }
    }
}
