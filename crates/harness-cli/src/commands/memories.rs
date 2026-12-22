//! Local review from onboarding or /memories. The terminal renders plain
//! text and the store rechecks all selected revisions before committing.
mod actions;
pub(crate) use actions::{command, slash, Action};
mod onboarding;
mod picker;
use std::collections::BTreeSet;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::Path;

use anyhow::{ensure, Context, Result};
use harness_store::{
    memories::{Inbox, Note},
    HistoryStore,
};

fn safe(text: &str) -> String {
    text.chars()
        .filter(|c| {
            *c == '\n'
                || (!c.is_control() && !matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        })
        .collect()
}

fn selection(input: &str, n: usize) -> Result<Vec<usize>> {
    let mut ids = BTreeSet::new();
    for spec in input.split([',', ' ']).filter(|x| !x.is_empty()) {
        let (a, b) = spec.split_once('-').unwrap_or((spec, spec));
        let a = a.parse::<usize>()?;
        let b = b.parse::<usize>()?;
        ensure!(a > 0 && a <= b && b <= n, "choose numbers from 1 to {n}");
        ids.extend(a - 1..b);
    }
    ensure!(!ids.is_empty(), "no selection");
    Ok(ids.into_iter().collect())
}

fn answer(reader: &mut impl BufRead, out: &mut impl Write, prompt: &str) -> Result<String> {
    write!(out, "{prompt} ")?;
    out.flush()?;
    let mut response = String::new();
    reader.read_line(&mut response)?;
    Ok(response.trim().to_lowercase())
}

fn confirm(reader: &mut impl BufRead, out: &mut impl Write, verb: &str) -> Result<bool> {
    Ok(matches!(
        answer(reader, out, &format!("{verb} these notes? [y/N]"))?.as_str(),
        "y" | "yes"
    ))
}

fn import_notice(count: usize) -> String {
    let noun = if count == 1 { "memory" } else { "memories" };
    format!("Imported {count} project {noun}.")
}

fn list(out: &mut impl Write, notes: &[Note], label: &str) -> Result<()> {
    if notes.is_empty() {
        return Ok(());
    }
    writeln!(out, "\n{label}")?;
    for (i, n) in notes.iter().enumerate() {
        let status = match (n.update, n.dismissed) {
            (true, true) => " · skipped update",
            (true, false) => " · updated",
            (false, true) => " · skipped",
            _ => "",
        };
        writeln!(
            out,
            "  {:>3}  {}  {}{status}",
            i + 1,
            n.source,
            safe(&n.title)
        )?;
    }
    Ok(())
}

pub(crate) async fn run(
    store: &HistoryStore,
    root: &Path,
    onboarding: Option<&crate::theme::Ui>,
    agent: Option<&harness_agent::Agent>,
) -> Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        ensure!(
            onboarding.is_some(),
            "Open a terminal to review project memories"
        );
        return Ok(());
    }
    let inbox = store
        .memory_inbox(root)
        .context("looking for local memories")?;
    open(store, root, onboarding, agent, inbox, None).await
}

async fn open(
    store: &HistoryStore,
    root: &Path,
    onboarding: Option<&crate::theme::Ui>,
    agent: Option<&harness_agent::Agent>,
    inbox: Inbox,
    initial: Option<onboarding::Choice>,
) -> Result<()> {
    for warning in &inbox.warnings {
        eprintln!("{}", safe(warning));
    }
    let interactive = std::env::var("TERM").as_deref() != Ok("dumb")
        && crossterm::terminal::size().is_ok_and(|(w, h)| w >= 44 && h >= 14);
    let choice = if let Some(ui) = onboarding {
        use onboarding::Choice;
        match onboarding::offer(store, root, &inbox, ui, interactive)? {
            Choice::Skip | Choice::Later => return Ok(()),
            choice => Some(choice),
        }
    } else {
        initial
    };
    if interactive && (!inbox.available.is_empty() || !inbox.saved.is_empty()) {
        return picker::run(store, root, &inbox, agent, choice).await;
    }
    review(
        store,
        root,
        inbox,
        choice == Some(onboarding::Choice::Sync),
        &mut io::stdin().lock(),
        &mut io::stdout().lock(),
    )
}

fn review(
    store: &HistoryStore,
    root: &Path,
    inbox: Inbox,
    mut sync_all: bool,
    reader: &mut impl BufRead,
    out: &mut impl Write,
) -> Result<()> {
    writeln!(
        out,
        "\nProject memories · {}",
        safe(&root.display().to_string())
    )?;
    writeln!(
        out,
        "Claude notes are project-specific. Codex notes may cover other projects."
    )?;
    writeln!(
        out,
        "Relevant excerpts from approved notes can be sent to your model. Check for secrets."
    )?;
    if !inbox.available.is_empty() {
        writeln!(
            out,
            "After import, unselected notes stay in /memories without reminders."
        )?;
    }
    list(out, &inbox.available, "Available to import")?;
    list(out, &inbox.saved, "Saved in this project")?;
    if inbox.available.is_empty() && inbox.saved.is_empty() {
        writeln!(out, "No local memories found.")?;
        return Ok(());
    }
    loop {
        let prompt = match (inbox.available.is_empty(), inbox.saved.is_empty()) {
            (_, true) => "Enter numbers to preview (1,3-5), or Enter to leave.",
            (true, _) => "Type f 1 to review and forget a saved note, or Enter to leave.",
            _ => "Enter numbers to preview (1,3-5), f 1 to review and forget, or Enter to leave.",
        };
        writeln!(out)?;
        let input = if sync_all {
            sync_all = false;
            format!("1-{}", inbox.available.len())
        } else {
            answer(reader, out, prompt)?
        };
        if input.is_empty() {
            return Ok(());
        }
        let remove = input.strip_prefix("f ");
        let notes = if remove.is_some() {
            &inbox.saved
        } else {
            &inbox.available
        };
        let ids = match selection(remove.unwrap_or(&input), notes.len()) {
            Ok(ids) => ids,
            Err(e) => {
                writeln!(out, "Invalid selection ({e})")?;
                continue;
            }
        };
        let mut versions = Vec::new();
        for i in ids {
            let note = &notes[i];
            writeln!(out, "\n── {} · {} ──", note.source, safe(&note.title))?;
            for line in safe(&note.body).lines() {
                writeln!(out, "  │ {line}")?;
            }
            versions.push(note.revision.clone());
        }
        let verb = if remove.is_some() { "Forget" } else { "Import" };
        if !confirm(reader, out, verb)? {
            continue;
        }
        if remove.is_some() {
            store.review_memories(root, &[], &[], &versions)?;
            writeln!(
                out,
                "Forgot {}. Source files are unchanged.",
                versions.len()
            )?;
        } else {
            store.import_copies(root, &inbox, &versions, &Default::default())?;
            writeln!(out, "{}", import_notice(versions.len()))?;
        }
        return Ok(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_confirmation_names_the_saved_memories() {
        assert_eq!(import_notice(1), "Imported 1 project memory.");
        assert_eq!(import_notice(3), "Imported 3 project memories.");
    }

    #[test]
    fn numbers_are_one_based_and_a_range_cannot_silently_select_everything() {
        assert_eq!(selection("2, 1-3", 3).unwrap(), [0, 1, 2]);
        for invalid in ["0", "4", "3-1", "1-99", "all", "-1", "1-"] {
            assert!(selection(invalid, 3).is_err());
        }
    }

    #[test]
    fn hostile_escapes_cannot_rewrite_the_review_and_no_never_means_yes() {
        assert!(!safe("note\u{1b}[2J\r\u{202e}").contains(['\u{1b}', '\r', '\u{202e}']));
        for input in ["", "no\n", "\n", "later\n"] {
            assert!(!confirm(&mut input.as_bytes(), &mut Vec::new(), "Import").unwrap());
        }
    }
}
