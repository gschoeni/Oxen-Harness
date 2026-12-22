//! Explicit local memory commands shared by the shell and chat.
use super::{onboarding, open, run, safe};
use anyhow::{ensure, Context, Result};
use harness_store::{
    memories::{MemoryMode, MemorySource},
    HistoryStore,
};
use std::{
    io::{self, IsTerminal},
    path::{Path, PathBuf},
};

#[derive(Debug, clap::Subcommand)]
pub(crate) enum Action {
    /// Review one source, optionally from its memory folder on another machine.
    Import {
        #[arg(value_parser=parse_source)]
        source: MemorySource,
        folder: Option<PathBuf>,
    },
    /// Export project copies into a fresh directory with Claude and Codex Markdown.
    Export { directory: PathBuf },
    /// Save a note locally, without contacting a model.
    Add {
        text: String,
        /// Share across all projects on this machine.
        #[arg(long)]
        personal: bool,
    },
    /// Undo the most recent native save in this project.
    Undo,
    /// Set local learning. Assisted uses a model and can incur charges.
    Mode {
        #[arg(value_parser=parse_mode)]
        mode: MemoryMode,
    },
}

fn parse_source(value: &str) -> Result<MemorySource, String> {
    match value.to_ascii_lowercase().as_str() {
        "claude" => Ok(MemorySource::Claude),
        "codex" => Ok(MemorySource::Codex),
        _ => Err("Choose claude or codex".into()),
    }
}

fn parse_mode(value: &str) -> Result<MemoryMode, String> {
    match value {
        "off" => Ok(MemoryMode::Off),
        "manual" => Ok(MemoryMode::Manual),
        "auto" => Ok(MemoryMode::Auto),
        "assisted" => Ok(MemoryMode::Assisted),
        _ => Err("Choose off, manual, auto or assisted (extra model calls)".into()),
    }
}

fn project(root: &Path) -> Result<&str> {
    root.to_str()
        .context("Memory requires a UTF-8 project path")
}

fn save(store: &HistoryStore, root: &Path, text: &str, personal: bool) -> Result<()> {
    let result = store.remember(project(root)?, personal, None, text)?;
    if result.is_some() {
        let scope = if personal { "personal" } else { "project" };
        println!("Remembered a {scope} note · /memories undo");
    } else {
        println!("Already saved.");
    }
    Ok(())
}

fn undo(store: &HistoryStore, root: &Path) -> Result<()> {
    let root = project(root)?;
    let revision = store
        .last_memory_change(root)?
        .context("No memory changes to undo here")?;
    store.undo_memory(root, &revision)?;
    println!("Undid the last memory change.");
    Ok(())
}

pub(crate) async fn command(
    store: &HistoryStore,
    root: &Path,
    action: Option<Action>,
    agent: Option<&harness_agent::Agent>,
) -> Result<()> {
    match action {
        None => run(store, root, None, agent).await,
        Some(Action::Import { source, folder }) => {
            ensure!(
                io::stdin().is_terminal() && io::stdout().is_terminal(),
                "Open a terminal to review the import"
            );
            let inbox = store
                .import_inbox(root, source, folder.clone())
                .with_context(|| {
                    format!(
                        "Scanning {} memories in {}",
                        source.name(),
                        folder.as_deref().map_or_else(
                            || "the default location".into(),
                            |p| p.display().to_string()
                        )
                    )
                })?;
            if inbox.available.is_empty() {
                for warning in &inbox.warnings {
                    eprintln!("{}", safe(warning));
                }
                println!(
                    "No {} memories to import. Check the source folder or open /memories for saved copies.",
                    source.name()
                );
                return Ok(());
            }
            open(
                store,
                root,
                None,
                agent,
                inbox,
                Some(onboarding::Choice::Review),
            )
            .await
        }
        Some(Action::Add { text, personal }) => save(store, root, &text, personal),
        Some(Action::Undo) => undo(store, root),
        Some(Action::Mode { mode }) => {
            store.set_memory_mode(project(root)?, mode)?;
            println!("Memory mode · {mode:?}");
            if mode == MemoryMode::Assisted {
                println!(
                    "Every four eligible turns, the small model (or chat model if unset) can review short chat excerpts and up to eight recent project notes. Uses credits."
                );
            }
            Ok(())
        }
        Some(Action::Export { directory }) => {
            let count = store.export_memories(root, &directory).with_context(|| {
                format!(
                    "Exporting memories to {} (choose a new directory)",
                    directory.display()
                )
            })?;
            println!(
                "Exported {count} project memories to {}. Review before sharing.",
                safe(&directory.display().to_string())
            );
            Ok(())
        }
    }
}

pub(crate) fn slash(arg: Option<&str>, remember: bool) -> Result<Option<Action>> {
    if remember {
        let text = arg.context("Use /remember [--personal] <note>")?;
        let (personal, text) = match text.strip_prefix("--personal ") {
            Some(note) => (true, note),
            None => (false, text),
        };
        ensure!(
            text != "--personal",
            "Enter a personal note after --personal"
        );
        return Ok(Some(Action::Add {
            text: text.to_string(),
            personal,
        }));
    }
    let Some(arg) = arg else { return Ok(None) };
    if let Ok(source) = parse_source(arg) {
        return Ok(Some(Action::Import {
            source,
            folder: None,
        }));
    }
    if arg == "undo" {
        return Ok(Some(Action::Undo));
    }
    let mode = parse_mode(arg).map_err(|_| {
        anyhow::anyhow!("Use /memories [claude | codex | undo | auto | manual | assisted | off]")
    })?;
    Ok(Some(Action::Mode { mode }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slash_save_defaults_to_project_and_undo_is_local() {
        let store = HistoryStore::open_in_memory().unwrap();
        let root = Path::new("/repo");
        save(&store, root, "Use pnpm", false).unwrap();
        save(&store, root, "Keep replies brief", true).unwrap();
        assert_eq!(store.project_memories("/elsewhere").unwrap().len(), 1);
        undo(&store, root).unwrap();
        assert!(store.project_memories("/elsewhere").unwrap().is_empty());
        assert!(save(&store, root, "My api key is secret", false).is_err());
    }
}
