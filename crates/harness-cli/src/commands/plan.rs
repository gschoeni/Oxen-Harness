//! The `/plan` command: plan mode.
//!
//! While plan mode is on the permission gate holds the working tree read-only
//! (see `harness_permissions::PermissionGate::set_plan_mode`) and the model
//! researches, then writes an execution plan to `.oxen-harness/plans/` — the
//! only path it can still write. Approving that file turns the latch off and
//! runs one turn with the plan as the authoritative brief.
//!
//! The mode is a *live* latch, never persisted: a plan belongs to the
//! conversation that produced it, and a new session should never start with
//! the tree silently locked.

use std::path::Path;

use anyhow::Result;
use harness_agent::plan_mode::{
    display_plan as display, read_plan, resolve_plan as resolve, PlanModeError, PLANS_DIR,
};
use harness_agent::Agent;

use crate::theme::Ui;

/// What the user asked `/plan` to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    /// `/plan` or `/plan on` — lock the tree and start researching.
    On,
    /// `/plan off` — unlock without approving anything.
    Off,
    /// `/plan approve [path]` — execute the plan (newest one by default).
    Approve(Option<String>),
    /// `/plan show [path]` — print the plan without running it.
    Show(Option<String>),
    /// Anything else, kept verbatim for the error message.
    Unknown(String),
}

/// Parse the raw remainder after `/plan`. A path keeps its spaces, so only the
/// first word is treated as the subcommand.
pub(crate) fn parse(rest: Option<&str>) -> Action {
    let rest = rest.map(str::trim).unwrap_or_default();
    if rest.is_empty() {
        return Action::On;
    }
    let (word, tail) = match rest.split_once(char::is_whitespace) {
        Some((word, tail)) => (word, Some(tail.trim()).filter(|t| !t.is_empty())),
        None => (rest, None),
    };
    let tail = tail.map(str::to_string);
    match word.to_ascii_lowercase().as_str() {
        "on" | "start" => Action::On,
        "off" | "stop" | "exit" => Action::Off,
        "approve" | "go" | "accept" => Action::Approve(tail),
        "show" | "cat" => Action::Show(tail),
        _ => Action::Unknown(rest.to_string()),
    }
}

/// `/plan [on|off|approve [path]|show [path]]`.
///
/// Returns the prompt the REPL should run next — `Some` only for an approved
/// plan, which executes through the same path a typed prompt takes.
pub(crate) fn handle_repl(
    rest: Option<String>,
    agent: &mut Agent,
    ui: &Ui,
    workspace: &Path,
) -> Result<Option<String>> {
    let action = parse(rest.as_deref());
    let refused = |error: &PlanModeError| {
        println!("  {} {}", ui.red("✗"), ui.dim(&error.to_string()));
    };
    if let Some(chat) = crate::combo::chat(agent) {
        use harness_runtime::combos::Stage;
        match action {
            Action::Approve(_) if !chat.combo.steps.includes(Stage::Implement) => {
                anyhow::bail!("Enable Implement with /combo steps first.")
            }
            Action::On if !chat.combo.steps.includes(Stage::Plan) => {
                anyhow::bail!("Enable Plan with /combo steps first.")
            }
            _ => {}
        }
    }
    match action {
        Action::On => match agent.enter_plan_mode() {
            Ok(()) => println!(
                "  {} {}",
                ui.brown("🗺 plan mode: on"),
                ui.dim("— the tree is read-only; ask for a plan, then /plan approve to run it"),
            ),
            Err(PlanModeError::Agent(e)) => return Err(e.into()),
            Err(e) => refused(&e),
        },
        Action::Off => match agent.leave_plan_mode() {
            Ok(()) => println!(
                "  {} {}",
                ui.brown("🗺 plan mode: off"),
                ui.dim("— the tree is writable again; no plan was approved"),
            ),
            Err(PlanModeError::Agent(e)) => return Err(e.into()),
            Err(e) => refused(&e),
        },
        Action::Show(path) => {
            let Some(path) = resolve(workspace, path.as_deref()) else {
                print_no_plan(ui);
                return Ok(None);
            };
            let text = read_plan(&path)?;
            println!(
                "  {}",
                ui.brown(&format!("🗺 {}", display(workspace, &path)))
            );
            println!("{}", ui.cream(text.trim_end()));
        }
        Action::Approve(path) => match agent.approve_plan(workspace, path.as_deref()) {
            Ok(approved) => {
                println!(
                    "  {} {}",
                    ui.green("🗺 plan approved:"),
                    ui.cream(&format!("{} — executing", approved.path)),
                );
                return Ok(Some(approved.prompt));
            }
            Err(PlanModeError::NoPlan) => print_no_plan(ui),
            Err(PlanModeError::Agent(e)) => return Err(e.into()),
            Err(e @ PlanModeError::Unreadable { .. }) => return Err(e.into()),
            Err(e) => refused(&e),
        },
        Action::Unknown(rest) => println!(
            "  {} {}",
            ui.red("✗"),
            ui.dim(&format!(
                "unknown `/plan {rest}` — expected on, off, approve [path], or show [path]"
            )),
        ),
    }
    Ok(None)
}

fn print_no_plan(ui: &Ui) {
    println!(
        "  {} {}",
        ui.red("✗"),
        ui.dim(&format!(
            "no plan found — `/plan` first, then let the model write one to {PLANS_DIR}/"
        )),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_parse_into_actions() {
        assert_eq!(parse(None), Action::On);
        assert_eq!(parse(Some("  ")), Action::On);
        assert_eq!(parse(Some("on")), Action::On);
        assert_eq!(parse(Some("OFF")), Action::Off);
        assert_eq!(parse(Some("approve")), Action::Approve(None));
        assert_eq!(
            parse(Some("approve plans/my plan.md")),
            Action::Approve(Some("plans/my plan.md".into()))
        );
        assert_eq!(parse(Some("show")), Action::Show(None));
        assert_eq!(parse(Some("show a.md")), Action::Show(Some("a.md".into())));
        assert_eq!(
            parse(Some("frobnicate")),
            Action::Unknown("frobnicate".into())
        );
    }

    #[test]
    fn the_newest_plan_wins_and_an_explicit_path_overrides_it() {
        let ws = tempfile::tempdir().unwrap();
        let dir = ws.path().join(PLANS_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(resolve(ws.path(), None), None);

        // Written oldest-first, then stamped explicitly: relying on the clock
        // between two writes is exactly the flake this test would hide.
        let older = dir.join("older.md");
        let newer = dir.join("newer.md");
        std::fs::write(&older, "# older").unwrap();
        std::fs::write(&newer, "# newer").unwrap();
        let stamp = |path: &Path, secs: u64| {
            let file = std::fs::File::options().write(true).open(path).unwrap();
            let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
            file.set_times(std::fs::FileTimes::new().set_modified(when))
                .unwrap();
        };
        stamp(&newer, 1_700_000_000);
        stamp(&older, 1_600_000_000);
        assert_eq!(resolve(ws.path(), None), Some(newer.clone()));

        // A subdirectory is not a plan; an explicit path (relative or
        // absolute) wins over the newest one; a missing path resolves to None.
        std::fs::create_dir(dir.join("archive")).unwrap();
        assert_eq!(resolve(ws.path(), None), Some(newer));
        assert_eq!(
            resolve(ws.path(), Some(".oxen-harness/plans/older.md")),
            Some(older.clone())
        );
        assert_eq!(
            resolve(ws.path(), Some(&older.display().to_string())),
            Some(older)
        );
        assert_eq!(resolve(ws.path(), Some("nope.md")), None);
    }
}
