//! `/fork` and `/rewind` — branch the trail without losing any of it.
//!
//! Both are forks (see `harness_agent::Agent::fork_through`): the original
//! session keeps every entry, and the REPL moves onto a copy. `/fork` copies
//! everything (try a different approach from here, keep the first attempt
//! on record); `/rewind` copies up to *before* a chosen earlier message, so
//! a wrong turn can be retried from the point it went wrong.
//!
//! A rewind can also put the workspace's files back (`/rewind <n> files`, or
//! the picker's offer): each turn that edits takes a checkpoint first (see
//! `harness_checkpoint`). The files it replaces are kept, and `/rewind undo`
//! brings them back.

use std::sync::Mutex;

use harness_checkpoint::{ChangeKind, FileChange};

use anyhow::Result;
use harness_agent::Agent;

use crate::picker::{self, Choice};
use crate::render::truncate;
use crate::repl_loop::ReplContext;
use crate::theme::Ui;

/// How much of a message the rewind picker shows per row.
const PREVIEW_CHARS: usize = 72;

/// `/fork`: continue on a copy of this session.
pub(crate) fn fork_repl(agent: &mut Agent, ui: &Ui, ctx: &ReplContext<'_>) -> Result<()> {
    let original = agent.session_id().to_string();
    let forked = agent.fork_through(None)?;
    *agent = ctx.adopt(forked);
    println!(
        "  {} {}",
        ui.green("⑂ forked the trail:"),
        ui.cream(&format!(
            "now on {} · the original ({}) keeps every entry",
            short(agent.session_id()),
            short(&original)
        )),
    );
    Ok(())
}

/// How many changed files a rewind lists before summarizing the rest.
const LISTED_CHANGES: usize = 12;

/// The files the last rewind replaced, for `/rewind undo`. One per process:
/// the REPL drives one session at a time.
static LAST_UNDO: Mutex<Option<String>> = Mutex::new(None);

/// What the words after `/rewind` ask for.
#[derive(Debug, PartialEq, Eq)]
enum RewindArgs<'a> {
    Undo,
    /// A message number (a picker when absent), and whether `files` was said.
    To {
        number: Option<&'a str>,
        files: bool,
    },
}

fn parse_args(rest: Option<&str>) -> RewindArgs<'_> {
    let mut words = rest.unwrap_or_default().split_whitespace().peekable();
    if words.peek() == Some(&"undo") {
        return RewindArgs::Undo;
    }
    let mut number = None;
    let mut files = false;
    for word in words {
        if word == "files" {
            files = true;
        } else {
            number = Some(word);
        }
    }
    RewindArgs::To { number, files }
}

/// `/rewind [n] [files]`: go back to just before the n-th message you sent
/// (a picker when `n` is omitted), on a fork — and, with `files` or a yes to
/// the offer, with the workspace's files as they were then. `/rewind undo`
/// brings back the files the last rewind replaced.
pub(crate) async fn rewind_repl(
    rest: Option<String>,
    agent: &mut Agent,
    ui: &Ui,
    ctx: &ReplContext<'_>,
) -> Result<()> {
    let (rest, files_asked) = match parse_args(rest.as_deref()) {
        RewindArgs::Undo => return undo(agent, ui).await,
        RewindArgs::To { number, files } => (number.map(str::to_owned), files),
    };
    let turns = agent.user_turns()?;
    if turns.is_empty() {
        println!(
            "  {}",
            ui.dim("nothing to rewind yet — no messages on this trail")
        );
        return Ok(());
    }
    let index = match rest.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(n) => match n.parse::<usize>() {
            Ok(n) if (1..=turns.len()).contains(&n) => n - 1,
            _ => {
                println!(
                    "  {}",
                    ui.red(&format!(
                        "`/rewind <n>` takes a message number from 1 to {}",
                        turns.len()
                    ))
                );
                return Ok(());
            }
        },
        None => match choose(ui, &turns) {
            Some(i) => i,
            None => {
                println!("  {}", ui.brown("Messages on this trail"));
                for (i, (_, text)) in turns.iter().enumerate() {
                    println!(
                        "    {} {}",
                        ui.accent(&format!("{}", i + 1)),
                        ui.dim(&preview(text)),
                    );
                }
                println!(
                    "  {}",
                    ui.dim("`/rewind <n>` goes back to just before message n")
                );
                return Ok(());
            }
        },
    };
    let (seq, text) = &turns[index];
    let original = agent.session_id().to_string();
    let plan = agent.rewind_files_plan(*seq).await?;
    let changes = plan.map(|plan| plan.changes).unwrap_or_default();
    let restore_files = !changes.is_empty() && (files_asked || offer_files(ui, &changes));
    if files_asked && changes.is_empty() {
        println!(
            "  {}",
            ui.dim(
                "no file changes to rewind — the turns from there on left the workspace as it is"
            )
        );
    }
    let (forked, restored) = agent.rewind_with_files(*seq, restore_files).await?;
    *agent = ctx.adopt(forked);
    if let Some(restored) = restored {
        println!(
            "  {} {}",
            ui.green("↶ files restored:"),
            ui.cream(&format!(
                "{} · `/rewind undo` brings them back",
                count(restored.changes.len())
            )),
        );
        *LAST_UNDO
            .lock()
            .map_err(|_| anyhow::anyhow!("the rewind undo slot was poisoned by a panic"))? =
            Some(restored.undo_commit);
    } else if !changes.is_empty() {
        println!(
            "  {}",
            ui.dim(&format!(
                "files left as they are ({} changed since) — `/rewind {} files` restores them",
                count(changes.len()),
                index + 1
            )),
        );
    }
    println!(
        "  {} {}",
        ui.green("↶ rewound:"),
        ui.cream(&format!(
            "back to just before message {} on a fork ({}); the full trail stays as {}",
            index + 1,
            short(agent.session_id()),
            short(&original)
        )),
    );
    println!(
        "  {} {}",
        ui.dim("✎ that message was:"),
        ui.dim(&preview(text)),
    );
    Ok(())
}

/// `/rewind undo`: put back the files the last rewind replaced.
async fn undo(agent: &Agent, ui: &Ui) -> Result<()> {
    let commit = LAST_UNDO
        .lock()
        .map_err(|_| anyhow::anyhow!("the rewind undo slot was poisoned by a panic"))?
        .take();
    let Some(commit) = commit else {
        println!(
            "  {}",
            ui.dim("nothing to undo — no rewind has restored files in this run")
        );
        return Ok(());
    };
    let restored = agent.restore_files(&commit).await?;
    println!(
        "  {} {}",
        ui.green("↷ rewind undone:"),
        ui.cream(&format!("{} put back", count(restored.changes.len()))),
    );
    Ok(())
}

/// Show what restoring would touch and ask whether to. No terminal to ask on
/// reads as "no": files are only ever rewritten on an explicit yes.
fn offer_files(ui: &Ui, changes: &[FileChange]) -> bool {
    println!(
        "  {}",
        ui.brown(&format!("{} changed since then", count(changes.len())))
    );
    for change in changes.iter().take(LISTED_CHANGES) {
        println!(
            "    {} {}",
            ui.accent(change_verb(change.kind)),
            ui.dim(&change.path)
        );
    }
    if changes.len() > LISTED_CHANGES {
        println!(
            "    {}",
            ui.dim(&format!("… and {} more", changes.len() - LISTED_CHANGES))
        );
    }
    const RESTORE: &str = "Conversation and files";
    let options = [
        Choice::new("Conversation only", "leave the files as they are now"),
        Choice::new(RESTORE, "also put the files back (undo with /rewind undo)"),
    ];
    picker::select(ui, "Rewind", "Rewind what?", &options, false)
        .ok()
        .flatten()
        .and_then(|chosen| chosen.into_iter().next())
        .is_some_and(|label| label == RESTORE)
}

fn change_verb(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Revert => "revert",
        ChangeKind::Remove => "remove",
        ChangeKind::Recreate => "recreate",
    }
}

fn count(files: usize) -> String {
    match files {
        1 => "1 file".to_string(),
        n => format!("{n} files"),
    }
}

fn choose(ui: &Ui, turns: &[(i64, String)]) -> Option<usize> {
    let options: Vec<Choice> = turns
        .iter()
        .enumerate()
        .map(|(i, (_, text))| Choice::new(format!("{}", i + 1), preview(text)))
        .collect();
    let chosen = picker::select(
        ui,
        "Rewind",
        "Go back to just before which message?",
        &options,
        false,
    )
    .ok()??;
    let label = chosen.into_iter().next()?;
    label.parse::<usize>().ok().map(|n| n - 1)
}

fn preview(text: &str) -> String {
    truncate(
        &text.split_whitespace().collect::<Vec<_>>().join(" "),
        PREVIEW_CHARS,
    )
}

fn short(id: &str) -> &str {
    &id[..id.len().min(8)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewind_arguments_name_a_message_files_or_an_undo() {
        assert_eq!(
            parse_args(None),
            RewindArgs::To {
                number: None,
                files: false
            }
        );
        assert_eq!(
            parse_args(Some(" 3 files ")),
            RewindArgs::To {
                number: Some("3"),
                files: true
            }
        );
        assert_eq!(
            parse_args(Some("files")),
            RewindArgs::To {
                number: None,
                files: true
            }
        );
        assert_eq!(parse_args(Some("undo")), RewindArgs::Undo);
    }
}
