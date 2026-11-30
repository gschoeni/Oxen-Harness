//! Turn orchestration for the live composer: own the terminal, drive the
//! agent's turn future and the input stream side by side, and drain the queue.
//!
//! [`run_prompt`] owns a whole prompt-then-drain sequence under one raw-mode
//! terminal; [`read_idle`] reads a single submission at the idle prompt with
//! the same pinned composer. Both hand their keystrokes to
//! [`Live::handle_key`](super::Live) and let the returned [`KeyAction`] drive
//! the queue, so idle and mid-turn input behave identically.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use harness_agent::{Agent, AgentError, AgentEvent};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::queue::MessageQueue;
use crate::render::truncate;
use crate::theme::Ui;
use crate::turn::MeterFacts;

use crate::interrupt::{arm_notice, interrupted_lines, CtrlC, ExitGuard};

use super::composer::{expand_pastes, Composer, History};
use super::dispatch::{apply_action, Residual};
use super::keys::KeyAction;
use super::terminal::{spawn_input, LiveTerminal, TitleState};
use super::text::composer_prompt;
use super::Live;

/// Run `first` (a prompt, or a `/retry` continuation of the transcript's
/// dangling turn), then drain any queued prompts in order, all under a single
/// owned live terminal so the composer stays pinned across the whole sequence.
///
/// Returns `(end_session, draft)`: `end_session` is true when the user asked to
/// quit (Ctrl-D on an empty composer); Ctrl-C only cancels the in-flight turn
/// and hands back to the idle prompt. `draft` is whatever unsent text was left
/// in the composer, so the caller can seed the idle prompt with it (a
/// half-typed next message isn't lost when the turn ends or is interrupted).
/// `seed` pre-fills the composer: a draft the user was writing when a
/// background result woke the agent stays in front of them.
pub(crate) async fn run_prompt(
    agent: &mut Agent,
    first: crate::turn::TurnRequest,
    ui: &Ui,
    queue: &mut MessageQueue,
    seed: &str,
) -> Result<(bool, String)> {
    let term = LiveTerminal::new(ui.decorates())?;
    let (rows, cols) = (term.rows, term.cols);
    // While the composer owns the terminal, a `spawn_agents` fleet must paint
    // through its pinned area (not a painter thread of its own). The guard
    // clears the flag on every exit from this function — including the early
    // returns below — so a cooked-mode fleet is never stranded un-painted.
    let fleet_hub = crate::fleet_ui::FleetHub::global();
    let _live = fleet_hub.mark_live();

    // The layout comes first: it probes the cursor (a reply on stdin) and
    // must do so before anything else reads the input stream.
    Live::conversation_started();
    let state = Rc::new(RefCell::new(Live::new(ui.clone(), cols, rows)));
    // The input thread only ever reads key/resize events and forwards them; it
    // never writes to the terminal. `stop` ends it; `paused` makes it yield the
    // event stream to an interactive tool (the picker) mid-turn.
    let stop = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let (mut rx, input) = spawn_input(&stop, &paused);
    // Show the meters in their pinned slots from the start of the turn.
    {
        let mut s = state.borrow_mut();
        // Arm the meters with the ledger so mid-turn `Usage` events and lane
        // spend can rebuild the context trailer live, agent or no agent.
        s.set_meters(MeterFacts::of(agent));
        if !seed.is_empty() {
            s.composer = Composer::seeded(seed);
        }
    }

    let mut next = Some(first);
    let mut exit = false;
    while let Some(request) = next.take() {
        match run_one_turn(agent, &request, &state, &mut rx, queue, &paused).await {
            TurnOutcome::Interrupted => {
                // Ctrl-C stops the agentic loop, not the session: cancel the
                // in-flight turn (and any queued drain), report how to pick it
                // back up, and fall through to the idle prompt.
                let mut s = state.borrow_mut();
                let ui = s.ui.clone();
                for line in interrupted_lines(&ui, crate::turn::ends_mid_turn(agent.messages())) {
                    s.print_line(&line);
                }
                s.render();
                break;
            }
            TurnOutcome::Done(result) => {
                // Learn this model's rate (once) so the refreshed trailer can
                // show the session's running cost. Cheap when already cached.
                crate::pricing::warm_for(agent.base_url(), agent.model()).await;
                {
                    let mut s = state.borrow_mut();
                    if let Err(e) = &result {
                        // Pre-fill the composer with /retry when there's a
                        // dangling turn to re-drive and nothing else pending,
                        // so a bare ⏎ picks the trail back up.
                        let seed = crate::turn::seed_retry(agent.messages(), e)
                            && queue.is_empty()
                            && s.composer_draft().is_empty();
                        for line in crate::turn::turn_failure_lines(agent, ui, e, seed) {
                            s.print_line(&line);
                        }
                        if seed {
                            s.composer.set_text("/retry");
                        }
                    }
                    // Refresh the pinned meters (they sit above the divider,
                    // not in the scrollback) with the turn's totals.
                    s.set_meters(MeterFacts::of(agent));
                    s.render();
                }
                // Auto-drain: send the next stacked message (more may still be
                // typed while it runs — they just keep stacking onto the queue).
                if let Some(msg) = queue.pop_front() {
                    let mut s = state.borrow_mut();
                    s.sync_queue(queue.items());
                    s.print_line(&format!(
                        "  {} {}",
                        ui.brown("▶ rolling the wagon:"),
                        ui.cream(&truncate(&msg, 80)),
                    ));
                    s.render();
                    next = Some(crate::turn::TurnRequest::Prompt(msg));
                }
            }
            TurnOutcome::SendNow(msg) => {
                let mut s = state.borrow_mut();
                s.print_line(&format!(
                    "  {} {}",
                    ui.brown("▶ interrupted — sending now:"),
                    ui.cream(&truncate(msg.lines().next().unwrap_or(&msg), 80)),
                ));
                s.render();
                next = Some(crate::turn::TurnRequest::Prompt(msg));
            }
            TurnOutcome::Exit => {
                exit = true;
                break;
            }
        }
    }

    // Stop the input thread (its poll timeout lets it exit promptly) and join it
    // before restoring the terminal.
    stop.store(true, Ordering::Relaxed);
    let _ = input.join();
    let needs_brave_key = state.borrow().needs_brave_key;
    // Capture any half-typed message so the idle prompt can keep it (unless the
    // session is ending, where it's moot).
    let draft = if exit {
        String::new()
    } else {
        state.borrow().composer_draft()
    };
    // Erase the session's chrome (meters, divider, composer) on the way out —
    // only conversation belongs in the scrollback. The next cooked-mode print
    // continues right below the last output line.
    let region_bottom = state.borrow().region_bottom;
    drop(state);
    term.restore(region_bottom);
    drop(_live); // clear the live flag before any cooked-mode prompt below

    // Now that the alt-screen/raw mode is torn down, offer to set up web search
    // if the agent tried it without a Brave key during the session.
    if needs_brave_key {
        crate::brave::prompt_after_failed_search(ui);
    }
    Ok((exit, draft))
}

/// The result of reading one submission at the idle prompt.
pub(crate) enum Idle {
    /// The user submitted this (a prompt to run or a `/command`).
    Submit(String),
    /// Ctrl+G: open this draft in `$EDITOR`, then come back with the result
    /// seeded into the composer.
    EditExternally(String),
    /// Ctrl-D on an empty box, or a confirmed double Ctrl-C — end the session.
    Exit,
    /// Ctrl-C then `d`: label this run as training data on the way out.
    Label,
    /// Background work finished while the agent was idle (a check-in, a
    /// build): run a delivery turn so the agent acts on it. Carries the
    /// unsent draft so it survives the turn.
    Wake(String),
}

/// Read one submission at the idle prompt using the pinned composer, then
/// tear the terminal down so the caller can run a turn or a command in cooked
/// mode. `seed` pre-fills the input (e.g. a draft carried over from a turn);
/// `history` is loaded for Up/Down recall and updated with the submission;
/// `meters` feeds the context-usage trailer pinned just above the divider —
/// armed rather than pre-rendered, so a fleet the last turn left running
/// keeps re-pricing it.
///
/// Returns [`Idle::Submit`] with the trimmed text, or [`Idle::Exit`] to quit.
pub(crate) async fn read_idle(
    ui: &Ui,
    queue: &mut MessageQueue,
    history: &mut Vec<String>,
    seed: &str,
    meters: MeterFacts,
    wake: bool,
) -> Result<Idle> {
    let term = LiveTerminal::new(ui.decorates())?;
    let (rows, cols) = (term.rows, term.cols);
    // Layout before the input thread: a cursor probe needs the stream quiet.
    let state = Rc::new(RefCell::new(Live::new(ui.clone(), cols, rows)));
    let stop = Arc::new(AtomicBool::new(false));
    let paused = Arc::new(AtomicBool::new(false));
    let (mut rx, input) = spawn_input(&stop, &paused);
    // The composer owns the terminal at idle too: a fleet the last turn left
    // running in the background keeps painting in the pinned block (never a
    // cooked-mode painter under raw mode), and its wrap-up lands here.
    let fleet_hub = crate::fleet_ui::FleetHub::global();
    let _live = fleet_hub.mark_live();
    let tasks = crate::endpoint::background_tasks();
    let mut changes = tasks.as_ref().map(|t| t.changes());
    let mut task_lines = background_lines(ui, tasks.as_deref(), cols).await;
    // Something may have finished while a command ran: wake straight away.
    let mut wake_now = wake && settled(tasks.as_deref()).await;

    {
        let mut s = state.borrow_mut();
        s.history = History::with_entries(history.clone());
        if !seed.is_empty() {
            s.composer = Composer::seeded(seed);
        }
        s.status_extra = task_lines.lines.clone();
        s.set_meters(meters);
        s.sync_queue(queue.items());
        s.set_title(TitleState::Idle);
        s.render();
    }

    // Staged Ctrl-C (armed by a Ctrl-C on an empty composer; any other key
    // disarms it) — the same guard the classic REPL uses.
    let mut guard = ExitGuard::default();
    // Esc twice within half a second on an empty composer opens the rewind
    // picker — the one thing Esc does at idle.
    let mut last_esc: Option<std::time::Instant> = None;
    let result = loop {
        if wake_now {
            break Idle::Wake(state.borrow().composer_draft());
        }
        // The idle loop has no ticker; it wakes on a deadline only when
        // something needs one: a pending key-event-burst media check (so a
        // dropped path with no trailing delimiter still collapses to a
        // chip), or a background fleet whose block animates in the pinned
        // area. (Bound first: a scrutinee temporary would hold the borrow
        // across the whole match.)
        let due = {
            let s = state.borrow();
            [
                s.media_check_due(),
                s.fleet_tick_due(),
                s.media_tick_due(),
                s.memory_tick_due(),
                task_lines.refresh_due,
            ]
            .into_iter()
            .flatten()
            .min()
        };
        let event = tokio::select! {
                ev = rx.recv() => ev,
                // A task started, finished or was killed: refresh the readout,
                // and wake the agent for anything it hasn't been handed.
                () = next_change(&mut changes) => {
                    task_lines = background_lines(ui, tasks.as_deref(), cols).await;
                    {
                        let mut s = state.borrow_mut();
                        s.status_extra = task_lines.lines.clone();
                        s.request_paint();
                        s.flush_paint();
                    }
                    wake_now = wake && settled(tasks.as_deref()).await;
                    continue;
                }
                () = sleep_until_due(due) => {
                    if task_lines.refresh_due.is_some_and(|at| at <= std::time::Instant::now()) {
                        task_lines = background_lines(ui, tasks.as_deref(), cols).await;
                        state.borrow_mut().status_extra = task_lines.lines.clone();
                        state.borrow_mut().request_paint();
                    }
                    let mut s = state.borrow_mut();
                    if s.tick_media_check() {
                        s.request_paint();
                    }
                    if s.tick_fleet() {
                        s.request_paint();
                    }
                    if s.tick_media_jobs() {
                        s.request_paint();
                    }
                    if s.tick_memory() {
                        s.request_paint();
                    }
                    s.flush_paint();
                    continue;
                }
        };
        match event {
            Some(Event::Key(key)) => {
                // While the exit is armed, a plain `d` opens the training-data
                // picker instead of typing into the (empty) composer.
                if key.kind == KeyEventKind::Press
                    && key.modifiers == KeyModifiers::NONE
                    && matches!(key.code, KeyCode::Char(c) if guard.wants_label(c))
                {
                    break Idle::Label;
                }
                let action = state.borrow_mut().handle_key(key, queue.len());
                if !matches!(action, KeyAction::Interrupt) {
                    guard.disarm();
                    state.borrow_mut().set_notice(None);
                }
                let residual = apply_action(&mut state.borrow_mut(), queue, action);
                match residual {
                    None => {}
                    Some(Residual::Submit(line)) => {
                        // At idle, Enter sends (vs. queueing during a turn) —
                        // unless a background lane is being watched
                        // (↑/↓ or alt+digit), in which case it steers that lane,
                        // exactly as it does mid-turn.
                        let trimmed = line.trim().to_string();
                        if trimmed.is_empty() {
                            state.borrow_mut().request_paint();
                        } else if let Some(result) = steer_watched_lane(&trimmed) {
                            let mut s = state.borrow_mut();
                            let ui = s.ui.clone();
                            let label = match result {
                                Ok(label) => label,
                                Err(error) => {
                                    s.print_line(&format!("  {}", ui.dim(&error)));
                                    s.composer.set_text(&line);
                                    s.request_paint();
                                    continue;
                                }
                            };
                            s.print_line(&format!(
                                "  {} {}",
                                ui.brown(&format!("🗣 steering {label}:")),
                                ui.cream(&truncate(
                                    trimmed.split('\n').next().unwrap_or(&trimmed),
                                    cols.saturating_sub(24) as usize
                                ))
                            ));
                            s.composer.set_text("");
                            s.request_paint();
                        } else {
                            break Idle::Submit(trimmed);
                        }
                    }
                    Some(Residual::Exit) => break Idle::Exit,
                    Some(Residual::ExternalEditor(draft)) => break Idle::EditExternally(draft),
                    // Esc at idle has no turn to cancel — and must never touch
                    // the draft. A double-Esc on an empty composer runs
                    // `/rewind` (the picker); anything else is inert.
                    Some(Residual::CancelTurn) => {
                        let empty = state.borrow().composer_draft().is_empty();
                        let double = last_esc.is_some_and(|at| at.elapsed() < DOUBLE_ESC_WINDOW);
                        last_esc = Some(std::time::Instant::now());
                        if empty && double {
                            break Idle::Submit("/rewind".to_string());
                        }
                    }
                    Some(Residual::Interrupt) => {
                        // Staged Ctrl-C: clear the draft first, then confirm,
                        // then exit — never a surprise quit mid-thought.
                        let mut s = state.borrow_mut();
                        let has_draft = !s.composer_draft().is_empty();
                        match guard.on_ctrl_c(has_draft) {
                            CtrlC::ClearDraft => {
                                s.cancel_edit();
                                s.composer.set_text("");
                                s.request_paint();
                            }
                            CtrlC::Arm => {
                                let (ui, cols) = (s.ui.clone(), s.cols as usize);
                                s.set_notice(Some(arm_notice(&ui, cols)));
                            }
                            CtrlC::Exit => break Idle::Exit,
                        }
                    }
                }
                state.borrow_mut().flush_paint();
            }
            Some(Event::Resize(c, r)) => {
                state.borrow_mut().handle_resize(c, r, queue.items());
            }
            Some(Event::Paste(text)) => {
                guard.disarm();
                let mut s = state.borrow_mut();
                s.set_notice(None);
                s.insert_paste(&text);
                s.render();
            }
            Some(_) => {}
            None => break Idle::Exit,
        }
    };

    *history = state.borrow().history.entries().to_vec();
    stop.store(true, Ordering::Relaxed);
    let _ = input.join();
    // Erase the idle chrome (meters, divider, completion hint, composer) on
    // the way out — only conversation belongs in the scrollback, and the
    // echoed submission below prints right where the conversation left off.
    let region_bottom = state.borrow().region_bottom;
    drop(state);
    term.restore(region_bottom);

    // Echo the submission into the scrollback (cooked mode) so it stays above
    // whatever output the turn/command prints next — mirroring how a typed
    // prompt used to remain on screen. The teardown left the cursor *on* the
    // blank row under the last line of output (where the spinner's blank
    // lead row sat), so one newline first keeps that row blank and the prompt
    // one row clear of the reply — the same single blank row that separates
    // every block.
    if let Idle::Submit(text) = &result {
        let (_, styled) = composer_prompt(ui, queue.len());
        println!("\n{styled}{}", ui.cream(text));
    }
    // The echo above shows what the composer showed (paste chips and all); the
    // caller gets the real text those chips stand for.
    Ok(match result {
        Idle::Submit(text) => Idle::Submit(expand_pastes(&text)),
        // The editor gets the real text too; chips would mean nothing to it.
        Idle::EditExternally(draft) => Idle::EditExternally(expand_pastes(&draft)),
        Idle::Exit => Idle::Exit,
        Idle::Label => Idle::Label,
        Idle::Wake(draft) => Idle::Wake(expand_pastes(&draft)),
    })
}

/// The next change to the background-task registry; never, without one.
async fn next_change(changes: &mut Option<tokio::sync::watch::Receiver<u64>>) {
    match changes {
        Some(rx) => {
            if rx.changed().await.is_err() {
                // The registry is gone: nothing more will change.
                *changes = None;
                std::future::pending::<()>().await;
            }
        }
        None => std::future::pending().await,
    }
}

/// Sleep until `due`; forever when nothing is due.
async fn sleep_until_due(due: Option<std::time::Instant>) {
    match due {
        Some(due) => tokio::time::sleep_until(due.into()).await,
        None => std::future::pending().await,
    }
}

/// Whether a background task finished without its output reaching the agent.
async fn settled(tasks: Option<&harness_tools::tasks::BackgroundTasks>) -> bool {
    match tasks {
        Some(tasks) => tasks.has_settled_unannounced().await,
        None => false,
    }
}

/// The pinned readout of background work at the idle prompt.
struct TaskLines {
    lines: Vec<String>,
    /// When the countdowns in `lines` next need redrawing; `None` when
    /// nothing is running.
    refresh_due: Option<std::time::Instant>,
}

/// How often running tasks' clocks are redrawn at idle.
const TASK_REFRESH: Duration = Duration::from_secs(15);

async fn background_lines(
    ui: &Ui,
    tasks: Option<&harness_tools::tasks::BackgroundTasks>,
    cols: u16,
) -> TaskLines {
    let Some(tasks) = tasks else {
        return TaskLines {
            lines: Vec::new(),
            refresh_due: None,
        };
    };
    let snapshot = tasks.snapshot().await;
    let lines = task_status_lines(ui, &snapshot, cols as usize);
    let running = snapshot.iter().any(|t| t.running);
    TaskLines {
        lines,
        refresh_due: running.then(|| std::time::Instant::now() + TASK_REFRESH),
    }
}

/// The most running tasks listed one per line; the rest are counted.
const TASK_LINES_SHOWN: usize = 3;

/// One line per running background task, check-ins first with how long until
/// they fire, then other commands with how long they've run and what they
/// last printed.
pub(crate) fn task_status_lines(
    ui: &Ui,
    tasks: &[harness_tools::tasks::TaskSummary],
    cols: usize,
) -> Vec<String> {
    let running: Vec<_> = tasks.iter().filter(|t| t.running).collect();
    if running.is_empty() {
        return Vec::new();
    }
    let mut rows: Vec<(u64, String)> = running
        .iter()
        .enumerate()
        .map(|(n, task)| {
            let text = match harness_tools::shell::check_in_delay(&task.command) {
                Some(delay) => {
                    let left = delay.as_secs().saturating_sub(task.elapsed_secs);
                    let what = task
                        .command
                        .split_once("&&")
                        .or_else(|| task.command.split_once(';'))
                        .map_or("timer", |(_, rest)| rest.trim());
                    let when = if left == 0 {
                        "now".to_string()
                    } else {
                        format!("in {}", short_duration(left))
                    };
                    format!("⏰ check-in {when} · {what}")
                }
                None => {
                    let mut line = format!(
                        "⚙ running {} · {}",
                        short_duration(task.elapsed_secs),
                        task.command
                    );
                    if !task.last_line.is_empty() {
                        line.push_str(&format!(" · {}", task.last_line.trim()));
                    }
                    line
                }
            };
            // Check-ins first, soonest first; then the rest in start order.
            let key = match harness_tools::shell::check_in_delay(&task.command) {
                Some(delay) => delay.as_secs().saturating_sub(task.elapsed_secs),
                None => u64::MAX / 2 + n as u64,
            };
            (key, text)
        })
        .collect();
    rows.sort_by_key(|(key, _)| *key);
    let width = cols.saturating_sub(4).max(20);
    let mut lines: Vec<String> = rows
        .iter()
        .take(TASK_LINES_SHOWN)
        .map(|(_, text)| format!("  {}", ui.dim(&truncate(text, width))))
        .collect();
    let more = rows.len().saturating_sub(TASK_LINES_SHOWN);
    let tail = if more > 0 {
        format!("+{more} more · /tasks to list, /tasks watch <n> to follow one")
    } else {
        "/tasks watch <n> follows one · /tasks kill <n> stops it".to_string()
    };
    lines.push(format!("  {}", ui.dim(&tail)));
    lines
}

/// `90` → `1m30s`, `3600` → `1h`, `45` → `45s`.
fn short_duration(secs: u64) -> String {
    match (secs / 3600, (secs % 3600) / 60, secs % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, 0) => format!("{m}m"),
        (0, m, s) => format!("{m}m{s}s"),
        (h, 0, _) => format!("{h}h"),
        (h, m, _) => format!("{h}h{m}m"),
    }
}

/// Extract a short "target" from a tool's JSON `arguments` to show beside the
/// spinner verb — the file being read/written, the shell command, the search
/// query, etc. — so the activity line says *what* it's working on. Returns
/// `None` when there's nothing useful (or the args don't parse), in which case
/// the spinner just shows the verb + timer.
pub(crate) fn tool_target(arguments: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(arguments).ok()?;
    // Try the fields most tools use, in rough priority order.
    let raw = ["path", "file", "command", "query", "pattern", "url"]
        .iter()
        .find_map(|k| v.get(*k).and_then(|x| x.as_str()))
        .filter(|s| !s.is_empty())?;
    // Keep it to a single line and bounded so the indicator never wraps.
    let one_line = raw.split(['\n', '\r']).next().unwrap_or(raw).trim();
    Some(truncate(one_line, 60))
}

/// The box an attached image's thumbnail is drawn into at submit, in cells.
const THUMBNAIL_COLS: usize = 32;
const THUMBNAIL_ROWS: usize = 8;

/// Two Escapes closer together than this, at idle, open the rewind picker.
const DOUBLE_ESC_WINDOW: std::time::Duration = std::time::Duration::from_millis(500);

/// What happened to a single turn in the live loop.
/// A message pushed in the instant after the turn's final drain (or during a
/// cancelled turn) would otherwise vanish — recover it onto the queue so it
/// still runs, as the next prompt.
fn recover_interjections(
    interject: &harness_agent::Interjections,
    queue: &mut crate::queue::MessageQueue,
) {
    for msg in interject.take_all() {
        queue.add(msg);
    }
}

/// Whether a mid-turn submission can be sent to the model as chat (steered
/// into a running turn, or queued): only plain prompts — a recognized
/// `/command` would reach the LLM as literal chat text instead of running.
/// A selected agent keeps ownership of the message even if it finishes
/// between selection and delivery. Failed sends stay in the composer.
fn steer_watched_lane(text: &str) -> Option<Result<String, String>> {
    if !stackable(text) {
        return None;
    }
    let hub = crate::fleet_ui::FleetHub::global();
    let board = hub.lock();
    let state = board.primary()?;
    let lane = state.lanes.get(state.focused?)?;
    Some(
        if lane.status == crate::fleet_ui::LaneStatus::Running
            && crate::endpoint::interject_lane(&lane.id, expand_pastes(text))
        {
            Ok(lane.label.clone())
        } else {
            Err(format!("{} is not accepting messages. Draft kept · Esc returns to main chat · /agents follow-up {} <message> continues it", lane.label, lane.id))
        },
    )
}

pub(super) fn stackable(text: &str) -> bool {
    matches!(
        crate::repl::parse_command(text),
        crate::repl::Command::Prompt(_)
    )
}

enum TurnOutcome {
    /// The turn finished on its own (success or agent error).
    Done(Result<String, AgentError>),
    /// Ctrl-C — cancel this turn and its queued drain; the session continues
    /// at the idle prompt.
    Interrupted,
    /// A bare ⏎ while messages waited on the turn's next step: the turn was
    /// cut short so they run now, as this prompt, instead of waiting for it.
    SendNow(String),
    /// Ctrl-D on an empty composer — end the session.
    Exit,
}

/// Drive one `run_turn` to completion while servicing the composer: keystrokes
/// stack onto `queue`, the spinner advances on a tick, and every event redraws
/// the bottom line.
async fn run_one_turn(
    agent: &mut Agent,
    request: &crate::turn::TurnRequest,
    state: &Rc<RefCell<Live>>,
    rx: &mut UnboundedReceiver<Event>,
    queue: &mut MessageQueue,
    paused: &Arc<AtomicBool>,
) -> TurnOutcome {
    // Pull any dropped files out of the line and announce them in the scroll
    // region before the turn starts. A `/retry` continuation carries no new
    // message, so there is nothing to extract or announce.
    let (text, attachments) = match request {
        crate::turn::TurnRequest::Prompt(prompt) => {
            let (text, attachments, warnings) = crate::attach::extract_attachments(prompt);
            let mut st = state.borrow_mut();
            let ui = st.ui.clone();
            for w in &warnings {
                st.print_line(&format!("  {} {}", ui.red("⚠"), ui.dim(w)));
            }
            if !attachments.is_empty() {
                let names: Vec<String> = attachments.iter().map(crate::attach::describe).collect();
                st.print_line(&format!(
                    "  {} {}",
                    ui.green("📎 attached:"),
                    ui.cream(&names.join(", "))
                ));
                // A picture of what was attached, where the terminal can draw
                // one — so "what's in [Image #2]?" shows the image it means.
                let protocol = crate::graphics::Protocol::detect();
                for attachment in attachments
                    .iter()
                    .filter(|a| a.kind == harness_llm::AttachmentKind::Image)
                {
                    if let Some(placed) = crate::graphics::place_bytes(
                        &attachment.bytes,
                        protocol,
                        THUMBNAIL_COLS.min(st.cols.saturating_sub(4) as usize),
                        THUMBNAIL_ROWS,
                    ) {
                        st.print_image(&placed);
                    }
                }
            }
            (text, attachments)
        }
        crate::turn::TurnRequest::Continue | crate::turn::TurnRequest::Deliver => {
            (String::new(), Vec::new())
        }
    };

    {
        let mut s = state.borrow_mut();
        s.begin_turn(queue.items());
        // Start the meter line's elapsed clock and flip the title to working.
        s.begin_elapsed();
    }

    // The steering channel into the running turn: messages pushed here are
    // drained at the loop's safe points, so the model sees them mid-work.
    // Cloned before the turn future takes `agent` (like the cancel token).
    let interject = agent.interjections();

    let cb = state.clone();
    let cb_paused = paused.clone();
    let on_event = move |event: &AgentEvent| {
        cb.borrow_mut().on_event(event, &cb_paused);
    };
    let turn: std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<String, AgentError>> + '_>,
    > = match request {
        crate::turn::TurnRequest::Prompt(_) => {
            Box::pin(agent.run_turn_with_attachments(text, attachments, on_event))
        }
        crate::turn::TurnRequest::Continue => Box::pin(agent.continue_turn(on_event)),
        crate::turn::TurnRequest::Deliver => Box::pin(async move {
            agent
                .deliver_pending(on_event)
                .await
                .map(Option::unwrap_or_default)
        }),
    };
    tokio::pin!(turn);

    let mut ticker = tokio::time::interval(Duration::from_millis(110));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            result = &mut turn => {
                let mut s = state.borrow_mut();
                s.finish();
                s.end_elapsed();
                // The turn is done — ring once for whoever looked away. (The
                // cancelled paths below deliberately stay silent: you don't
                // need calling back to a screen you just interrupted.)
                s.bell();
                drop(s);
                recover_interjections(&interject, queue);
                return TurnOutcome::Done(result);
            }
            maybe_event = rx.recv() => {
                match maybe_event {
                    Some(Event::Key(key)) => {
                        let action = state.borrow_mut().handle_key(key, queue.len());
                        let residual = apply_action(&mut state.borrow_mut(), queue, action);
                        match residual {
                            None => {}
                            Some(Residual::Submit(line)) => {
                                let trimmed = line.trim();
                                let mut s = state.borrow_mut();
                                if trimmed.is_empty() {
                                    // A bare ⏎ with messages still waiting on
                                    // the turn's next step sends them now: the
                                    // turn ends here and they run as the next
                                    // prompt. (A lane's messages are its own —
                                    // only the main turn's count.)
                                    let waiting = interject.take_all();
                                    if !waiting.is_empty() {
                                        s.finish();
                                        s.end_elapsed();
                                        return TurnOutcome::SendNow(waiting.join("\n\n"));
                                    }
                                } else if stackable(trimmed) {
                                    // Steer the running turn — or, while a
                                    // fleet lane is being watched (↑/↓, alt+digit),
                                    // that lane: the message is delivered at
                                    // its next safe point (not queued for
                                    // after). Ctrl+Enter / Ctrl+Q stack a
                                    // follow-up for later.
                                    // Only the main turn's messages can be
                                    // sent early (a bare ⏎), so only they
                                    // carry the hint.
                                    let (target, hint) = match steer_watched_lane(trimmed) {
                                        Some(Ok(label)) => (format!("🗣 steering {label}:"), ""),
                                        Some(Err(error)) => {
                                            let ui = s.ui.clone();
                                            s.print_line(&format!("  {}", ui.dim(&error)));
                                            s.composer.set_text(&line);
                                            s.request_paint();
                                            continue;
                                        }
                                        None => {
                                            interject.push(expand_pastes(trimmed));
                                            (
                                                "🗣 queued for the next step:".to_string(),
                                                "  · ⏎ again to send now",
                                            )
                                        }
                                    };
                                    let ui = s.ui.clone();
                                    s.print_line(&format!(
                                        "  {} {}{}",
                                        ui.brown(&target),
                                        ui.cream(&truncate(
                                            trimmed.split('\n').next().unwrap_or(trimmed),
                                            80
                                        )),
                                        ui.dim(hint),
                                    ));
                                } else {
                                    // A /command can't stack — the queue drains
                                    // as prompts for the model, which would
                                    // receive "/model …" as chat text. Keep it
                                    // in the composer to run once the turn ends.
                                    let ui = s.ui.clone();
                                    s.print_line(&format!(
                                        "  {} {}",
                                        ui.brown("⛺"),
                                        ui.dim(
                                            "commands don't stack in the wagon — \
                                             kept in the composer to run after this turn"
                                        ),
                                    ));
                                    s.composer.set_text(trimmed);
                                }
                                s.sync_queue(queue.items());
                                s.request_paint();
                            }
                            // Ctrl-C and Esc both cancel the running turn —
                            // Ctrl-C because cancelling *is* its clear-first
                            // stage (the idle prompt then owns the staged
                            // exit), Esc because that is all it ever does.
                            Some(Residual::Interrupt) | Some(Residual::CancelTurn) => {
                                let mut s = state.borrow_mut();
                                s.finish();
                                s.end_elapsed();
                                drop(s);
                                recover_interjections(&interject, queue);
                                return TurnOutcome::Interrupted;
                            }
                            // The editor needs the whole terminal; mid-turn
                            // the transcript is streaming into it.
                            Some(Residual::ExternalEditor(_)) => {}
                            Some(Residual::Exit) => {
                                let mut s = state.borrow_mut();
                                s.finish();
                                s.end_elapsed();
                                return TurnOutcome::Exit;
                            }
                        }
                        state.borrow_mut().flush_paint();
                    }
                    Some(Event::Resize(cols, rows)) => {
                        state.borrow_mut().handle_resize(cols, rows, queue.items());
                    }
                    Some(Event::Paste(text)) => {
                        let mut s = state.borrow_mut();
                        s.insert_paste(&text);
                        s.render();
                    }
                    Some(_) => {}
                    None => {}
                }
            }
            _ = ticker.tick() => {
                let mut s = state.borrow_mut();
                s.tick_spinner();
                // The meter line's spinner + whole-second timer (and the
                // matching terminal title) ride this same tick.
                s.refresh_title();
                s.request_paint();
                // A running fleet animates in the pinned area on the same tick.
                if s.tick_fleet() {
                    s.request_paint();
                }
                // So does the block of generations rendering on the hub.
                if s.tick_media_jobs() {
                    s.request_paint();
                }
                // The memory readout samples on its own clock (cached).
                if s.tick_memory() {
                    s.request_paint();
                }
                // A settled key-event-burst drop collapses to a media chip here.
                if s.tick_media_check() {
                    s.request_paint();
                }
                s.flush_paint();
            }
        }
    }
}

#[cfg(test)]
mod tests {

    fn task(
        id: u64,
        command: &str,
        elapsed_secs: u64,
        last_line: &str,
    ) -> harness_tools::tasks::TaskSummary {
        harness_tools::tasks::TaskSummary {
            id,
            command: command.into(),
            running: true,
            exit_code: None,
            killed: false,
            elapsed_secs,
            last_line: last_line.into(),
        }
    }

    #[test]
    fn the_idle_readout_puts_check_ins_first_with_their_countdown() {
        let ui = crate::theme::Ui::plain();
        let lines = task_status_lines(
            &ui,
            &[
                task(1, "npm run dev", 330, "Listening on :3000"),
                task(2, "sleep 1200 && python sweep.py status", 344, ""),
                task(3, "sleep 90; curl localhost:3000/health", 30, ""),
            ],
            120,
        );
        assert_eq!(lines.len(), 4, "{lines:#?}");
        assert!(
            lines[0].contains("⏰ check-in in 1m · curl localhost:3000/health"),
            "{lines:#?}"
        );
        assert!(lines[1].contains("⏰ check-in in 14m16s · python sweep.py status"));
        assert!(lines[2].contains("⚙ running 5m30s · npm run dev · Listening on :3000"));
        assert!(lines[3].contains("/tasks watch <n>"));
    }

    #[test]
    fn finished_tasks_leave_no_readout_and_extras_are_counted() {
        let ui = crate::theme::Ui::plain();
        let mut done = task(1, "cargo build", 9, "");
        done.running = false;
        assert!(task_status_lines(&ui, &[done], 80).is_empty());
        let many: Vec<_> = (0..5).map(|i| task(i, "make", i, "")).collect();
        let lines = task_status_lines(&ui, &many, 80);
        assert_eq!(lines.len(), 4);
        assert!(lines[3].contains("+2 more"));
    }

    #[test]
    fn durations_read_short() {
        assert_eq!(short_duration(45), "45s");
        assert_eq!(short_duration(90), "1m30s");
        assert_eq!(short_duration(600), "10m");
        assert_eq!(short_duration(3600), "1h");
        assert_eq!(short_duration(5400), "1h30m");
    }

    use super::{short_duration, stackable, task_status_lines};

    #[test]
    fn only_plain_prompts_stack_onto_the_queue() {
        // Prompts (including slash-prefixed text no command recognizes) stack.
        assert!(stackable("fix the failing test"));
        assert!(stackable("/unknown thing"));
        // Recognized commands don't — they'd reach the model as chat text.
        assert!(!stackable("/model claude-sonnet-4-6"));
        assert!(!stackable("/retry"));
        assert!(!stackable("/q"));
    }
}
