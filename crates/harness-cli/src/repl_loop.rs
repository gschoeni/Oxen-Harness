//! The interactive REPL drivers: read one line (via the classic readline or
//! the live bottom-pinned box), dispatch it through [`handle_line`], repeat.
//!
//! Command *parsing* lives in [`crate::repl`]; turn *execution* in
//! [`crate::turn`]. This module is the loop that connects them: prompt
//! history, the stacked-queue reminder, and the `/command` dispatch table.

use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use harness_agent::Agent;
use harness_store::HistoryStore;
use rustyline::DefaultEditor;

use crate::queue::MessageQueue;
use crate::repl::{parse_command, Command};
use crate::theme::{self, Ui};
use crate::training::{self, ReviewOutcome};
use crate::turn::{ends_mid_turn, run_turn_and_drain, TurnRequest};
use crate::{commands, live};

/// Rebuild the live agent on an earlier session's transcript. `main` owns the
/// pieces a resume needs (client, tools, config, stream rules), so it hands the
/// REPL a closure rather than the parts.
pub(crate) type AgentFactory<'a> = dyn Fn(&str) -> Result<Agent> + 'a;

/// Session-scoped context for a REPL run: the values set once at startup and
/// threaded through the line handler. Bundling them keeps [`handle_line`] to
/// the state that actually varies (the agent, UI, and queue).
///
/// The session id is the one exception to "set once" — `/resume` moves the
/// whole REPL onto another trail — so it lives behind a cell and is read
/// through [`ReplContext::session`].
pub(crate) struct ReplContext<'a> {
    pub(crate) store: &'a Arc<HistoryStore>,
    pub(crate) workspace_root: &'a Path,
    /// The Oxen endpoint media and `/repository` use, even in a local-model
    /// chat (see `endpoint::hub_base_url`).
    pub(crate) hub_base_url: &'a str,
    session: RefCell<String>,
    resume: &'a AgentFactory<'a>,
}

impl<'a> ReplContext<'a> {
    pub(crate) fn new(
        store: &'a Arc<HistoryStore>,
        session: &str,
        workspace_root: &'a Path,
        hub_base_url: &'a str,
        resume: &'a AgentFactory<'a>,
    ) -> Self {
        Self {
            store,
            workspace_root,
            hub_base_url,
            session: RefCell::new(session.to_string()),
            resume,
        }
    }

    /// The session the REPL is on right now.
    pub(crate) fn session(&self) -> String {
        self.session.borrow().clone()
    }

    /// Build the agent for `session_id` and move the REPL onto it, so the exit
    /// screen and `/export` follow the trail the user actually picked up.
    pub(crate) fn resume_agent(&self, session_id: &str) -> Result<Agent> {
        let agent = (self.resume)(session_id)?;
        live::forget_results();
        *self.session.borrow_mut() = session_id.to_string();
        crate::presence::switch_session(session_id);
        Ok(agent)
    }

    /// Move the REPL onto an agent built elsewhere (a fork), so the exit
    /// screen and `/export` follow it.
    pub(crate) fn adopt(&self, agent: Agent) -> Agent {
        *self.session.borrow_mut() = agent.session_id().to_string();
        crate::presence::switch_session(agent.session_id());
        agent
    }
}

/// The classic readline REPL for pipes, dumb terminals, and
/// `OXEN_HARNESS_CLASSIC_INPUT`: a blocking line prompt with persistent,
/// cross-session Up-arrow history, dispatching each line through [`handle_line`].
/// The live-terminal counterpart is [`run_box_repl`].
pub(crate) async fn run_classic_repl(
    agent: &mut Agent,
    ui: &mut Ui,
    ctx: &ReplContext<'_>,
    mut first: Option<String>,
) -> Result<()> {
    // A persistent prompt history: Up-arrow recalls prompts from earlier
    // sessions, not just this one. Load whatever's on disk, then append each new
    // prompt so the history survives across runs (and a crash mid-session).
    let history_config = rustyline::Config::builder()
        .max_history_size(1000)
        .map_err(|e| anyhow::anyhow!(e))?
        .build();
    let mut editor: DefaultEditor = rustyline::Editor::with_config(history_config)?;
    let history_path = prompt_history_path();
    if let Some(path) = &history_path {
        // Missing file on first run is expected — ignore it.
        let _ = editor.load_history(path);
    }
    let mut queue = MessageQueue::default();
    // A half-typed message left in the live composer when a turn ends; it seeds
    // the next idle prompt so typing isn't wiped when the agent finishes. On a
    // resumed transcript that stopped mid-turn, pre-fill /retry so a bare ⏎
    // picks the trail back up.
    let mut carryover = if ends_mid_turn(agent.messages()) {
        "/retry".to_string()
    } else {
        String::new()
    };
    // Staged Ctrl-C, shared with the live composer (rustyline already cleared
    // the press's half-typed line, so there is never a draft to clear here).
    let mut exit_guard = crate::interrupt::ExitGuard::default();
    loop {
        // Remind the user about stacked messages waiting to be sent.
        if !queue.is_empty() {
            println!(
                "  {} {}",
                ui.brown(&format!("⛺ {} stacked in the wagon", queue.len())),
                ui.dim("— /queue to review, /queue run to send"),
            );
        }
        // Recomputed each turn so a mid-session theme switch takes effect.
        let prompt = theme::prompt(ui);
        // A faint rule + blank line set the input apart from the output above.
        // Only on an interactive terminal — piped/scripted runs stay clean.
        if std::io::IsTerminal::is_terminal(&std::io::stdout()) {
            println!("\n{}", theme::divider(ui));
        }
        // Seed the line with any draft carried over from the live composer, so a
        // message typed while the agent was finishing continues uninterrupted.
        let seed = std::mem::take(&mut carryover);
        // A first message given with `--prompt` is sent as if it were typed.
        let read = if let Some(line) = first.take() {
            println!("{prompt}{line}");
            Ok(line)
        } else if seed.is_empty() {
            editor.readline(&prompt)
        } else {
            editor.readline_with_initial(&prompt, (&seed, ""))
        };
        match read {
            // Ctrl-C then `d` (+ ⏎ here, since readline hands us whole lines):
            // label the run as training data, then leave.
            Ok(line)
                if exit_guard.armed() && line.trim() == crate::interrupt::LABEL_KEY.to_string() =>
            {
                exit_guard.disarm();
                if label_run(agent, ui, ctx) == ReviewOutcome::Labeled {
                    print!("{}", theme::death_screen(ui, &ctx.session()));
                    break;
                }
            }
            Ok(line) => {
                exit_guard.disarm();
                let mut new_history = editor.add_history_entry(line.as_str()).unwrap_or(false);
                let exit = handle_line(&line, agent, ui, &mut queue, &mut carryover, ctx).await?;
                // Fold any prompts queued during the turn — typed into the live
                // composer or added via `/queue add` — into the history too, so
                // queued prompts are recallable next session, not just ones typed
                // at the idle prompt.
                for prompt in queue.take_authored() {
                    if editor.add_history_entry(prompt.as_str()).unwrap_or(false) {
                        new_history = true;
                    }
                }
                // Persist once per turn so prompts survive even an abrupt exit.
                if new_history {
                    if let Some(path) = &history_path {
                        let _ = editor.append_history(path);
                    }
                }
                if exit {
                    break;
                }
            }
            // Staged Ctrl-C: the press already cleared the half-typed line
            // (rustyline discards it); confirm before actually leaving, or
            // take `d` ⏎ to label the run first.
            Err(rustyline::error::ReadlineError::Interrupted) => {
                match exit_guard.on_ctrl_c(false) {
                    crate::interrupt::CtrlC::Exit => {
                        print!("{}", theme::death_screen(ui, &ctx.session()));
                        break;
                    }
                    // No draft exists here, so the first press always arms.
                    _ => println!("{}", crate::interrupt::arm_notice(ui, classic_cols())),
                }
            }
            // Ctrl-D: leave cleanly.
            Err(rustyline::error::ReadlineError::Eof) => {
                print!("{}", theme::death_screen(ui, &ctx.session()));
                break;
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// A wake-up after less idle time than this came with no real wait behind it.
/// Scheduled check-ins sleep at least 20 seconds, so they never count.
const SPIN_IDLE: Duration = Duration::from_secs(10);

/// How many wake-ups with no wait between them pause automatic delivery.
const SPIN_LIMIT: u32 = 12;

/// Stops background results from waking the agent in a tight loop.
///
/// It judges the pace of the wake-ups, never their number: an agent that
/// checks a training run every twenty minutes all night is doing its job,
/// however often it wakes. A model whose background commands end at once and
/// wake it again burns a turn every few seconds, and nobody is there to see
/// it. Only that pattern pauses delivery, until the user's next message.
#[derive(Default)]
struct WakeGuard {
    back_to_back: u32,
}

impl WakeGuard {
    /// Whether background results may still wake the agent.
    fn armed(&self) -> bool {
        self.back_to_back < SPIN_LIMIT
    }

    /// Record a wake-up that came after `idle` at the prompt.
    fn on_wake(&mut self, idle: Duration) {
        if idle < SPIN_IDLE {
            self.back_to_back += 1;
        } else {
            self.back_to_back = 0;
        }
    }

    fn on_user_message(&mut self) {
        self.back_to_back = 0;
    }
}

/// The interactive REPL for a live terminal: a bordered, bottom-pinned box
/// composer (multi-line, history, queue) for both idle input and in-turn
/// queueing. Reads one submission at idle via [`live::read_idle`], then dispatches
/// it (a `/command` or a prompt) through [`handle_line`] in cooked mode.
pub(crate) async fn run_box_repl(
    agent: &mut Agent,
    ui: &mut Ui,
    ctx: &ReplContext<'_>,
    mut first: Option<String>,
) -> Result<()> {
    let history_path = prompt_history_path();
    let mut history = load_prompt_history(history_path.as_deref());
    let mut queue = MessageQueue::default();
    // A half-typed message left in the live composer when a turn ends, seeding
    // the next idle box so typing continues uninterrupted. On a resumed
    // transcript that stopped mid-turn, pre-fill /retry so a bare ⏎ picks the
    // trail back up.
    let mut seed = if ends_mid_turn(agent.messages()) {
        "/retry".to_string()
    } else {
        String::new()
    };
    let mut wake_guard = WakeGuard::default();
    loop {
        if !wake_guard.armed() {
            println!(
                "  {}",
                ui.dim(&format!(
                    "⏸ background results woke the agent {SPIN_LIMIT} times back to back with \
                     no wait between them — the next ones wait for your message"
                )),
            );
        }
        if !queue.is_empty() {
            println!(
                "  {} {}",
                ui.brown(&format!("⛺ {} stacked in the wagon", queue.len())),
                ui.dim("— /queue to review, /queue run to send"),
            );
        }
        if let Some(screen) = crate::screen::current() {
            screen.borrow_mut().follow_session(&ctx.session());
        }
        let meters = crate::turn::MeterFacts::of(agent);
        let idle_since = Instant::now();
        // A first message given with `--prompt` is sent as if it were typed:
        // echoed, remembered for Up-arrow recall, and run.
        let idle = if let Some(line) = first.take() {
            live::echo_submission(ui, queue.len(), &line);
            if history.last() != Some(&line) {
                history.push(line.clone());
            }
            live::Idle::Submit(line)
        } else {
            live::read_idle(
                ui,
                &mut queue,
                &mut history,
                &seed,
                meters,
                wake_guard.armed(),
            )
            .await?
        };
        match idle {
            live::Idle::Exit => {
                print!("{}", theme::death_screen(ui, &ctx.session()));
                break;
            }
            // Ctrl-C then `d`: label the run as training data, then leave. A
            // cancelled picker (or nothing to label) drops back to the prompt.
            live::Idle::Label => {
                if label_run(agent, ui, ctx) == ReviewOutcome::Labeled {
                    print!("{}", theme::death_screen(ui, &ctx.session()));
                    break;
                }
            }
            live::Idle::EditExternally(draft) => {
                seed = match crate::screen::lend(|| external_edit(&draft)) {
                    Ok(edited) => edited,
                    Err(e) => {
                        println!("  {} {}", ui.red("⚠"), ui.dim(&format!("editor: {e}")));
                        draft
                    }
                };
                continue;
            }
            live::Idle::Wake(draft) => {
                wake_guard.on_wake(idle_since.elapsed());
                println!(
                    "\n  {}",
                    ui.brown("⏰ background work finished — waking the agent"),
                );
                let mut carryover = draft;
                let exit = crate::turn::run_turn_and_drain(
                    agent,
                    TurnRequest::Deliver,
                    ui,
                    &mut queue,
                    &mut carryover,
                )
                .await?;
                seed = carryover;
                if exit {
                    print!("{}", theme::death_screen(ui, &ctx.session()));
                    break;
                }
            }
            live::Idle::Submit(line) => {
                wake_guard.on_user_message();
                let mut carryover = String::new();
                let exit = handle_line(&line, agent, ui, &mut queue, &mut carryover, ctx).await?;
                seed = carryover;
                // Fold any prompts queued during the turn into the recallable
                // history too, then persist (survives an abrupt exit).
                for authored in queue.take_authored() {
                    if history.last() != Some(&authored) {
                        history.push(authored);
                    }
                }
                save_prompt_history(history_path.as_deref(), &history);
                if exit {
                    break;
                }
            }
        }
    }
    Ok(())
}

/// The terminal width for the classic REPL's one-off notices (80 when unknown).
fn classic_cols() -> usize {
    crossterm::terminal::size()
        .map(|(c, _)| c as usize)
        .unwrap_or(80)
}

/// The Ctrl-C → `d` path: open the training-data picker for the current
/// session (shared by the box and classic REPLs).
fn label_run(agent: &Agent, ui: &Ui, ctx: &ReplContext<'_>) -> ReviewOutcome {
    training::prompt_session_review(ctx.store, &ctx.session(), agent, ui)
}

/// Handle one line of input. Returns `Ok(true)` when the REPL should exit.
async fn handle_line(
    line: &str,
    agent: &mut Agent,
    ui: &mut Ui,
    queue: &mut MessageQueue,
    carryover: &mut String,
    ctx: &ReplContext<'_>,
) -> Result<bool> {
    match parse_command(line) {
        Command::Empty => {}
        Command::Exit => {
            print!("{}", theme::death_screen(ui, &ctx.session()));
            return Ok(true);
        }
        Command::Help => match crate::screen::current() {
            Some(screen) => screen.borrow_mut().show_help(),
            None => print!("{}", theme::help(ui)),
        },
        Command::Update => {
            if commands::update::handle_repl(ui, ctx).await? {
                return Ok(true);
            }
        }
        Command::Theme(args) => commands::theme::handle_repl(args, agent, ui).await?,
        Command::Queue(rest) => {
            // `/queue run` may stream turns that the user can Ctrl-C to quit.
            if commands::queue::handle_repl(rest, queue, agent, ui, carryover).await? {
                print!("{}", theme::death_screen(ui, &ctx.session()));
                return Ok(true);
            }
        }
        Command::CodeReview(rest) => {
            // A running review streams turns the user can Ctrl-C to quit.
            if commands::review::handle_repl(rest, agent, ui, ctx.workspace_root).await? {
                print!("{}", theme::death_screen(ui, &ctx.session()));
                return Ok(true);
            }
        }
        // `/departing` is the themed alias of `/location`; both persist.
        Command::Departing(rest) | Command::Location(rest) => {
            commands::location::handle_repl(rest, agent, ui, ctx).await?
        }
        Command::Skills => print_skills(ui, ctx.workspace_root),
        command @ (Command::Memories(_) | Command::Remember(_)) => {
            let action = match command {
                Command::Memories(arg) => commands::memories::slash(arg.as_deref(), false),
                Command::Remember(arg) => commands::memories::slash(arg.as_deref(), true),
                _ => None.context("Invalid memory command"),
            };
            let result = match action {
                Ok(action) => {
                    commands::memories::command(ctx.store, ctx.workspace_root, action, Some(agent))
                        .await
                }
                Err(e) => Err(e),
            };
            if let Err(e) = result {
                eprintln!("Memory action failed ({e:#})");
            }
        }
        Command::Context => print_context(ui, ctx.workspace_root),
        Command::Rules(rest) => {
            commands::rules::handle_repl(rest, agent, ui, ctx.workspace_root).await?
        }
        Command::Auth(rest) => commands::auth::handle_repl(rest, agent, ui)?,
        Command::Compression(rest) => commands::compression::handle_repl(rest, agent, ui)?,
        Command::Permissions(rest) => commands::permissions::handle_repl(rest, agent, ui)?,
        Command::Plan(rest) => {
            // An approved plan comes back as the prompt to run, so execution
            // takes exactly the path a typed message would.
            let approved = commands::plan::handle_repl(rest, agent, ui, ctx.workspace_root)?;
            // A chat on a combo moves with plan mode: onto its plan stage,
            // or back to implementing.
            if let Err(e) = crate::combo::after_plan_command(agent, approved.is_some(), ui).await {
                println!("  {} {}", ui.red("✗"), ui.dim(&format!("{e:#}")));
            }
            if let Some(prompt) = approved {
                if run_turn_and_drain(agent, TurnRequest::Prompt(prompt), ui, queue, carryover)
                    .await?
                {
                    print!("{}", theme::death_screen(ui, &ctx.session()));
                    return Ok(true);
                }
            }
        }
        Command::Combo(rest) => {
            if let Err(e) = crate::combo::handle_repl(rest, agent, ui).await {
                println!("  {} {}", ui.red("✗"), ui.dim(&format!("{e:#}")));
            }
        }
        Command::Usage(rest) => {
            commands::usage::handle_repl(rest, ctx.store, &ctx.session(), ui).await
        }
        Command::Agents(rest) => {
            commands::agents::handle_repl(rest, ctx.store, &ctx.session(), ui).await
        }
        Command::Tasks(rest) => commands::tasks::handle_repl(rest, ui).await,
        Command::Gallery(rest) => commands::gallery::handle_repl(rest, ui)?,
        Command::Repository(rest) => {
            commands::repository::handle_repl(rest, ctx.workspace_root, ctx.hub_base_url, ui)
                .await?
        }
        Command::Resume(rest) => commands::resume::handle_repl(rest, agent, ui, ctx).await?,
        Command::Fork => commands::rewind::fork_repl(agent, ui, ctx)?,
        Command::Rewind(rest) => commands::rewind::rewind_repl(rest, agent, ui, ctx).await?,
        Command::Preview => commands::preview::handle_repl(ui),
        Command::Model(rest) => commands::model::handle_repl(rest, agent, ui).await?,
        Command::Export(dest) => export(ctx.store, &ctx.session(), dest, ui)?,
        Command::Retry => {
            // Only a transcript that stops mid-turn has anything to re-drive;
            // retrying a settled conversation would confuse the model (and
            // the user).
            if !ends_mid_turn(agent.messages()) {
                println!(
                    "  {} {}",
                    ui.dim("nothing to retry —"),
                    ui.dim("the last turn finished (send a new message instead)"),
                );
                return Ok(false);
            }
            if run_turn_and_drain(agent, TurnRequest::Continue, ui, queue, carryover).await? {
                print!("{}", theme::death_screen(ui, &ctx.session()));
                return Ok(true);
            }
        }
        Command::Prompt(prompt) => {
            // Ctrl-C mid-stream ends the expedition just like quitting does.
            if run_turn_and_drain(agent, TurnRequest::Prompt(prompt), ui, queue, carryover).await? {
                print!("{}", theme::death_screen(ui, &ctx.session()));
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Print the skills discovered for this workspace (global + project, with the
/// user's enable/disable preferences), and where to add more. Skills apply when
/// a session starts, so a mid-session edit shows here but reaches the agent on
/// the next run.
fn print_skills(ui: &Ui, workspace_root: &Path) {
    let skills = harness_runtime::skills::list(workspace_root, &harness_runtime::skills::load());
    if skills.is_empty() {
        println!(
            "  {}",
            ui.dim("no skills yet — teach the agent a workflow:")
        );
        println!(
            "  {}",
            ui.dim("drop a SKILL.md folder in ~/.oxen-harness/skills/ (or .oxen-harness/skills/")
        );
        println!(
            "  {}",
            ui.dim("in this repo). See \"Adding a skill\" in the README.")
        );
        return;
    }
    println!("  {}", ui.brown("know-how on hand:"));
    for s in &skills {
        let scope = match s.scope {
            harness_tools::SkillScope::Global => "global",
            harness_tools::SkillScope::Project => "project",
        };
        let status = match (s.draft, s.enabled) {
            (true, _) => "  (draft)",
            (false, true) => "",
            (false, false) => "  (off)",
        };
        println!(
            "    {} {}{}",
            ui.accent(&format!("{:<20}", s.name)),
            ui.dim(&format!("[{scope}]")),
            ui.red(status),
        );
        println!("      {}", ui.cream(&s.description));
    }
    println!(
        "  {}",
        ui.dim("the model loads a skill's instructions on demand; new skills apply to new runs")
    );
}

/// `/context` — the convention files folded into this session's system prompt.
/// A silent prompt change is a bad prompt change: this is where a user checks
/// what the model was told about their project, and what it costs every turn.
fn print_context(ui: &Ui, workspace_root: &Path) {
    let found = harness_runtime::context_files::discover(workspace_root);
    if found.files.is_empty() {
        println!(
            "  {}",
            ui.dim("no project conventions found — the model has only its own guidelines")
        );
        println!(
            "  {}",
            ui.dim("drop an AGENTS.md in this repo and it rides in every prompt here")
        );
        return;
    }

    println!("  {}", ui.brown("project conventions in the prompt:"));
    for file in found.always_apply() {
        println!(
            "    {} {}{}",
            ui.accent(&format!("{:<32}", file.display)),
            ui.dim(&format!("[{}]", file.scope.label())),
            ui.red(if file.truncated { "  (clipped)" } else { "" }),
        );
    }
    let scoped: Vec<_> = found.scoped().collect();
    if !scoped.is_empty() {
        println!(
            "  {}",
            ui.brown("path-scoped (surfaced when you touch a match):")
        );
        for file in scoped {
            println!(
                "    {} {}",
                ui.accent(&format!("{:<32}", file.display)),
                ui.dim(&file.globs.join(", ")),
            );
        }
    }
    // The section sits in the cached prefix, so this is a once-per-session
    // cost rather than a per-turn one — worth saying, since the number looks
    // alarming next to a short prompt.
    let chars = found.prompt_section().chars().count();
    println!(
        "  {}",
        ui.dim(&format!(
            "~{chars} characters of prompt (cached prefix — billed once per session)"
        ))
    );
}

/// `/export [path]` — save the session transcript as JSONL, or report its size.
fn export(store: &Arc<HistoryStore>, session: &str, dest: Option<String>, ui: &Ui) -> Result<()> {
    let jsonl = store.export_jsonl(session)?;
    let count = jsonl.lines().count();
    match dest {
        Some(path) => {
            std::fs::write(&path, &jsonl).with_context(|| format!("writing {path}"))?;
            println!(
                "  {} {}",
                ui.green("🏆 Oregon Top Ten saved:"),
                ui.cream(&format!("{count} entries → {path}")),
            );
        }
        None => println!(
            "  {} {}",
            ui.brown("This journey so far:"),
            ui.dim(&format!(
                "{count} journal entries (pass a path to save JSONL)"
            )),
        ),
    }
    Ok(())
}

/// File backing the readline prompt history, so Up-arrow recalls prompts typed
/// in previous CLI sessions (separate from the SQLite chat transcript store).
fn prompt_history_path() -> Option<std::path::PathBuf> {
    harness_config::paths::prompt_history_file().ok()
}

/// First line of a prompt-history file whose entries are escaped (see
/// [`escape_history_entry`]). A file without it predates escaping and holds
/// every entry verbatim, backslashes included; it is rewritten with the
/// header on the next save.
const HISTORY_HEADER: &str = "#oxen-harness-history v2";

/// Load the flat prompt-history file (one entry per line) for box-mode recall.
/// Entries are unescaped only when the file carries [`HISTORY_HEADER`]; a
/// legacy file (no header) loads verbatim, so a pre-escaping prompt such as a
/// regex `\d+\n` or a `C:\\new` path is not mangled.
fn load_prompt_history(path: Option<&Path>) -> Vec<String> {
    let Some(text) = path.and_then(|p| std::fs::read_to_string(p).ok()) else {
        return Vec::new();
    };
    let mut lines = text.lines();
    let escaped = lines.clone().next() == Some(HISTORY_HEADER);
    if escaped {
        lines.next();
    }
    lines
        .filter(|l| !l.is_empty())
        .map(|l| {
            if escaped {
                unescape_history_entry(l)
            } else {
                l.to_string()
            }
        })
        .collect()
}

/// Persist the prompt history under [`HISTORY_HEADER`], one entry per line,
/// with backslashes and newlines escaped so a multi-line prompt recalls as it
/// was typed next run. Saving a legacy file upgrades it: its verbatim entries
/// are escaped here and unescaped on the next load, round-tripping unchanged.
fn save_prompt_history(path: Option<&Path>, entries: &[String]) {
    if let Some(p) = path {
        let body = std::iter::once(HISTORY_HEADER.to_string())
            .chain(entries.iter().map(|e| escape_history_entry(e)))
            .collect::<Vec<_>>()
            .join("\n");
        let _ = std::fs::write(p, body);
    }
}

/// `\` → `\\`, newline → `\n`, so the one-line-per-entry file stays valid.
fn escape_history_entry(entry: &str) -> String {
    entry.replace('\\', "\\\\").replace('\n', "\\n")
}

/// The inverse of [`escape_history_entry`], applied only to files that carry
/// [`HISTORY_HEADER`].
fn unescape_history_entry(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Hand `draft` to `$VISUAL`/`$EDITOR` (default `vi`) as a Markdown file and
/// return what the editor saved. The terminal is in cooked mode here, between
/// two composer sessions, so the editor gets it whole.
pub(crate) fn external_edit(draft: &str) -> Result<String> {
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| "vi".to_string());
    // A private directory keeps unapproved memory drafts out of shared paths.
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("draft.md");
    std::fs::write(&path, draft)?;
    // `$EDITOR` may carry flags (`code --wait`): split like a shell would.
    let mut parts = editor.split_whitespace();
    let program = parts
        .next()
        .ok_or_else(|| anyhow::anyhow!("EDITOR is empty"))?;
    let status = std::process::Command::new(program)
        .args(parts)
        .arg(&path)
        .status()
        .map_err(|e| anyhow::anyhow!("could not run `{editor}`: {e}"))?;
    if !status.success() {
        anyhow::bail!("`{editor}` exited with {status}");
    }
    let edited = std::fs::read_to_string(&path)?;
    dir.close().context("removing the temporary editor draft")?;
    Ok(edited.trim_end().to_string())
}

#[cfg(test)]
mod tests {
    use super::{WakeGuard, SPIN_IDLE, SPIN_LIMIT};
    use std::time::Duration;

    /// The overnight case: a monitor that waits between checks is never
    /// paused, however many times it wakes.
    #[test]
    fn wakes_with_a_wait_between_them_never_pause() {
        let mut guard = WakeGuard::default();
        for _ in 0..SPIN_LIMIT * 20 {
            guard.on_wake(Duration::from_secs(20));
            assert!(guard.armed());
        }
    }

    #[test]
    fn back_to_back_wakes_pause_until_the_user_speaks() {
        let mut guard = WakeGuard::default();
        for _ in 0..SPIN_LIMIT - 1 {
            guard.on_wake(Duration::ZERO);
            assert!(guard.armed());
        }
        guard.on_wake(SPIN_IDLE - Duration::from_millis(1));
        assert!(!guard.armed());
        guard.on_user_message();
        assert!(guard.armed());
    }

    #[test]
    fn one_real_wait_clears_a_run_of_quick_wakes() {
        let mut guard = WakeGuard::default();
        for _ in 0..SPIN_LIMIT - 1 {
            guard.on_wake(Duration::ZERO);
        }
        guard.on_wake(SPIN_IDLE);
        for _ in 0..SPIN_LIMIT - 1 {
            guard.on_wake(Duration::ZERO);
        }
        assert!(guard.armed());
    }

    #[test]
    fn prompt_history_keeps_newlines_across_runs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history");
        let entries = vec![
            "one line".to_string(),
            "two\nlines\\with a backslash".to_string(),
        ];
        super::save_prompt_history(Some(&path), &entries);
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.starts_with(super::HISTORY_HEADER));
        assert_eq!(super::load_prompt_history(Some(&path)), entries);
    }

    #[test]
    fn legacy_history_loads_verbatim_and_upgrades_on_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history");
        // Written before escaping existed: no header, backslash sequences are
        // literal text the user typed, not escapes.
        let legacy = "plain\nsplit on \"\\n\" and fix C:\\\\new\\\\file\nregex \\d+\\n";
        std::fs::write(&path, legacy).unwrap();
        let loaded = super::load_prompt_history(Some(&path));
        assert_eq!(
            loaded,
            vec![
                "plain".to_string(),
                "split on \"\\n\" and fix C:\\\\new\\\\file".to_string(),
                "regex \\d+\\n".to_string(),
            ]
        );
        // Saving upgrades the file; the entries round-trip unchanged.
        super::save_prompt_history(Some(&path), &loaded);
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .starts_with(super::HISTORY_HEADER));
        assert_eq!(super::load_prompt_history(Some(&path)), loaded);
    }
}
