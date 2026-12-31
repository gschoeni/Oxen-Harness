//! Combos in the terminal: `/combo`, `--combo`, and the stage logic around
//! every turn.
//!
//! The rules (which model a stage runs on, which stage a turn runs in) come
//! from [`harness_runtime::combos`], and the chat's combo lives in the same
//! `session_state` slot the desktop uses, so a chat put on a combo in one
//! front end is on it in the other. What is here is the terminal's side:
//! swapping this process's one agent between models, and saying so.

use std::io::IsTerminal;
use std::path::PathBuf;

use anyhow::{anyhow, bail, Result};
use harness_agent::{Agent, ModelRoles, PlanVerdict, StageModel};
use harness_runtime::combos::{
    follow_up, parse_inline, ChatCombo, Combo, Files, Follow, Scope, Stage, Steps, TurnEnd,
    AUTO_FIX_PROMPT, NO_PLAN_PROMPT,
};
use harness_store::{COMBO_STATE, MODE_CLOUD, PLAN_MODE_STATE};

use crate::commands::model::ModelRow;
use crate::picker::{self, Choice};
use crate::theme::Ui;

/// The name an unsaved `--combo plan=…` runs under.
const INLINE_NAME: &str = "inline";

/// The workspace this chat's agent is rooted in.
pub(crate) fn workspace_of(agent: &Agent) -> PathBuf {
    workspace(agent)
}

/// After a review an auto combo ran: the prompt for its one fix turn, when
/// the review found problems and the combo's cap allows spending on them.
pub(crate) fn fix_prompt(agent: &Agent, run: Run, ui: &Ui) -> Result<Option<String>> {
    let to_fix = chat(agent).is_some_and(|c| c.stage == Stage::Fix && c.fix_next);
    if !to_fix || !run.may_spend(agent, "fixing the findings", ui)? {
        return Ok(None);
    }
    Ok(Some(AUTO_FIX_PROMPT.to_string()))
}

fn workspace(agent: &Agent) -> PathBuf {
    agent
        .config()
        .attachment_root
        .clone()
        .unwrap_or_else(|| PathBuf::from("."))
}

fn files(agent: &Agent) -> Files {
    // Tests run against the workspace's own file only: the user's real
    // `~/.oxen-harness/combos.json` must never shape (or be shaped by) one.
    if cfg!(test) {
        return Files {
            user: None,
            project: Some(workspace(agent).join(harness_runtime::combos::PROJECT_COMBOS_FILE)),
            snapshot: false,
        };
    }
    Files::for_workspace(Some(&workspace(agent)))
}

/// The combo this chat runs, if any. A state row that can't be read is
/// logged and treated as no combo: the chat stays usable on its model, and
/// the developer log says why its combo went quiet.
pub(crate) fn chat(agent: &Agent) -> Option<ChatCombo> {
    match agent
        .usage_store()
        .session_state(agent.session_id(), COMBO_STATE)
    {
        Ok(chat) => chat,
        Err(e) => {
            harness_agent::errlog::record(
                agent.config().error_log.as_deref(),
                "combo_state_unreadable",
                serde_json::json!({ "session": agent.session_id(), "error": e.to_string() }),
            );
            None
        }
    }
}

/// Record whether this chat is in plan mode, in the slot the desktop reads,
/// so a chat left planning in one front end is still locked in the other.
pub(crate) fn record_plan_mode(agent: &Agent) -> Result<()> {
    let store = agent.usage_store();
    if agent.plan_mode() {
        store.save_session_state(agent.session_id(), PLAN_MODE_STATE, &true)
    } else {
        store.clear_session_state(agent.session_id(), PLAN_MODE_STATE)
    }
    .map_err(|e| anyhow!("recording plan mode for this chat: {e}"))
}

fn save(agent: &Agent, chat: &ChatCombo) -> Result<()> {
    agent
        .usage_store()
        .save_session_state(agent.session_id(), COMBO_STATE, chat)
        .map_err(|e| anyhow!("recording this chat's combo: {e}"))
}

fn stage_model(chat: &ChatCombo, stage: Stage) -> StageModel {
    let seat = chat.seat(stage);
    StageModel {
        stage: stage.name().to_string(),
        model: seat.model,
        effort: seat.effort,
        tier: seat.tier,
    }
}

fn roles(combo: Option<&Combo>) -> ModelRoles {
    // Tests take no roles from the user's real `limits.json`.
    let limits = if cfg!(test) {
        harness_runtime::limits::Limits::default()
    } else {
        harness_runtime::limits::load()
    };
    let utility = combo.map(|l| l.utility.clone()).unwrap_or_default();
    ModelRoles {
        smol: utility.smol.or(limits.smol_model),
        summary: utility.summary.or(limits.summary_model),
        study: limits.study_model,
    }
}

/// Where the session's model directory finds a model other than the chat's:
/// the held local server for a local model, the saved connection for a cloud
/// model reached from a local chat, and otherwise the session's own client.
pub(crate) fn endpoints() -> harness_agent::Endpoints {
    let unreachable = |reason: String| harness_agent::ModelEndpoint {
        client: None,
        context_window: None,
        max_output_tokens: None,
        accepts_images: None,
        unavailable: Some(reason),
    };
    harness_agent::Endpoints::new(move |model| {
        let serving = crate::local::serving();
        if let Some(local_id) = crate::local::installed_local(model) {
            // Never the session's client for a local model that isn't the
            // one running: the hub has not heard of it.
            return Some(match serving.filter(|(id, _, _)| *id == local_id) {
                Some((id, base_url, context)) => harness_agent::ModelEndpoint {
                    client: Some(harness_llm::OxenClient::new(base_url, "local", &id)),
                    context_window: Some(context),
                    max_output_tokens: None,
                    accepts_images: Some(false),
                    unavailable: None,
                },
                None => unreachable(format!(
                    "it runs on this machine and isn't loaded (the terminal runs one local \
                     model, the chat's; give this role a cloud model, or /model {local_id})"
                )),
            });
        }
        // A local chat's client reaches only its own server, so a cloud
        // model there needs the saved connection's.
        let client = match serving {
            Some(_) => match harness_runtime::connection::build_client(model) {
                Ok(client) => Some(client),
                Err(e) => return Some(unreachable(e.to_string())),
            },
            None => None,
        };
        Some(harness_agent::ModelEndpoint {
            client,
            context_window: harness_local::limits::context_window(model),
            max_output_tokens: harness_local::limits::max_output_tokens(model),
            accepts_images: harness_local::limits::accepts_images(model),
            unavailable: None,
        })
    })
}

/// Move the session's agent onto `model`, cloud or local, and record the
/// move on its session row. Unlike `/model` this is not a pick: nothing is
/// remembered as the default for new chats.
async fn seat(agent: &mut Agent, model: &str, ui: &Ui) -> Result<()> {
    if let Some(local_id) = crate::local::installed_local(model) {
        return match crate::commands::model::move_to_local(agent, &local_id, ui).await? {
            Some(_) => Ok(()),
            None => bail!("couldn't start the local model {local_id}"),
        };
    }
    if crate::local::is_local(agent.model()) {
        let client =
            harness_runtime::connection::build_client(model).map_err(|e| anyhow!("{e}"))?;
        agent.set_client(client);
        crate::local::release();
    }
    agent.set_model(model);
    agent.set_context_window(harness_local::limits::context_window(model));
    agent.set_max_output_tokens(harness_local::limits::max_output_tokens(model));
    agent.set_accepts_images(harness_local::limits::accepts_images(model));
    agent
        .usage_store()
        .set_session_model(
            agent.session_id(),
            &harness_store::SessionEndpoint {
                model,
                base_url: agent.base_url(),
                mode: MODE_CLOUD,
                context_window: harness_local::limits::context_window(model).map(|w| w as i64),
            },
        )
        .map_err(|e| anyhow!("recording {model} on this session: {e}"))?;
    Ok(())
}

/// Columns a stage rule may fill, leaving the last one free so a terminal
/// that wraps early doesn't break it.
fn rule_width() -> usize {
    crossterm::terminal::size()
        .map(|(cols, _)| cols as usize)
        .unwrap_or(80)
        .saturating_sub(1)
        .min(100)
}

/// The line between two stages: `── plan on MODEL ──────── why`. What follows
/// it ran on that model. The reason goes first when the terminal is narrow,
/// then the line; the stage and model always show.
fn stage_rule(ui: &Ui, stage: &str, model: &str, why: &str, width: usize) -> String {
    const LEAD: &str = "  ── ";
    let head = format!("{LEAD}{stage} on {model}");
    let room = width.saturating_sub(crate::width::str_width(&head));
    // A space each side of the line, and at least two cells of line.
    let why_cells = crate::width::str_width(why) + 1;
    let (line, why) = match room.checked_sub(why_cells + 1) {
        Some(line) if line >= 2 => (line, format!(" {why}")),
        _ => (room.saturating_sub(1), String::new()),
    };
    format!(
        "{}{} {} {} {}{}",
        ui.dim(LEAD),
        ui.brown(stage),
        ui.dim("on"),
        ui.cream(model),
        ui.dim(&"─".repeat(line)),
        ui.dim(&why),
    )
}

/// Put the agent on `stage`: its model (a swap only when it differs), effort
/// and tier, the combo's utility roles, and the stage on every later usage
/// row. Draws a rule when the stage or the model changed.
async fn enter_stage(
    agent: &mut Agent,
    chat: &mut ChatCombo,
    stage: Stage,
    why: &str,
    ui: &Ui,
) -> Result<()> {
    let target = stage_model(chat, stage);
    let moved = agent.model() != target.model;
    if moved {
        seat(agent, &target.model, ui).await?;
        crate::pricing::warm_for(agent.base_url(), &target.model).await;
    }
    agent.enter_stage(&chat.combo.name, &target);
    agent.set_roles(roles(Some(&chat.combo)));
    crate::endpoint::follow_fleet(agent);
    let changed = chat.stage != stage;
    chat.stage = stage;
    save(agent, chat)?;
    if moved || changed {
        println!(
            "\n{}",
            stage_rule(ui, stage.name(), agent.model(), why, rule_width())
        );
    }
    Ok(())
}

/// Bring a rebuilt agent back to its chat's recorded stage: the stage on its
/// spend and the combo's roles. The model is already right (the session row
/// names it).
pub(crate) fn restore(agent: &mut Agent) {
    // A chat left in plan mode (here or on the desktop) comes back locked.
    // A read that fails locks too: the safe way to be wrong about a tree.
    let planning = agent
        .usage_store()
        .session_state::<bool>(agent.session_id(), PLAN_MODE_STATE)
        .map_or(true, |on| on.unwrap_or(false));
    // Set both ways: a mid-session /resume shares one gate between chats,
    // and a chat that was not planning must not inherit the last one's lock.
    if let Some(gate) = agent.permission_gate() {
        gate.set_plan_mode(planning);
    }
    let Some(chat) = chat(agent) else {
        return;
    };
    agent.enter_stage(&chat.combo.name, &stage_model(&chat, chat.stage));
    agent.set_roles(roles(Some(&chat.combo)));
    crate::endpoint::follow_fleet(agent);
}

/// Resolve what `--combo` or `/combo NAME` named: a saved combo, or a
/// one-line `plan=…,implement=…` spec.
fn resolve(agent: &Agent, given: &str) -> Result<(Combo, bool)> {
    let given = given.trim();
    if let Some(saved) = files(agent).find(given) {
        return Ok((saved, true));
    }
    if given.contains('=') {
        return Ok((parse_inline(INLINE_NAME, given)?, false));
    }
    let known: Vec<String> = files(agent)
        .list()
        .into_iter()
        .map(|e| e.combo.name)
        .collect();
    if known.is_empty() {
        bail!(
            "there is no combo called `{given}`. Make one with \
             `/combo new {given} plan=MODEL implement=MODEL review=MODEL`"
        )
    }
    bail!(
        "there is no combo called `{given}`. Saved combos: {}",
        known.join(", ")
    )
}

/// Switching combos keeps the original chat model as the inheritance root.
fn combo_base(agent: &Agent) -> String {
    chat(agent)
        .map(|c| c.base_model)
        .unwrap_or_else(|| agent.model().to_string())
}

/// Put this chat on a combo. A saved one is remembered for new chats.
async fn use_combo(agent: &mut Agent, combo: Combo, saved: bool, ui: &Ui) -> Result<()> {
    combo.check()?;
    let base_model = combo_base(agent);
    let mut next = ChatCombo::new(combo, base_model, saved);
    let stage = next.combo.steps.starting_stage(agent.plan_mode());
    // Force the announcement even when the stage's model is the chat's.
    next.stage = if stage == Stage::Plan {
        Stage::Implement
    } else {
        Stage::Plan
    };
    let why = format!("{} combo", next.combo.name);
    enter_stage(agent, &mut next, stage, &why, ui).await?;
    if saved {
        if let Err(e) = harness_runtime::models::set_selected_combo(Some(&next.combo.name)) {
            println!(
                "  {} {e}",
                ui.dim("couldn't remember this combo for new chats:")
            );
        }
    }
    Ok(())
}

/// Take this chat off its combo, back onto the model it had before.
async fn leave(agent: &mut Agent, ui: &Ui) -> Result<()> {
    let Some(current) = chat(agent) else {
        println!("  {}", ui.dim("this chat isn't on a combo"));
        return Ok(());
    };
    if agent.model() != current.base_model {
        seat(agent, &current.base_model, ui).await?;
    }
    forget(agent)?;
    forget_default(ui);
    println!(
        "  {} {}",
        ui.brown("🐂 combo off:"),
        ui.cream(&format!("every stage on {}", agent.model()))
    );
    Ok(())
}

/// Drop the chat's combo without moving its model: the user just picked a
/// single model with `/model`.
pub(crate) fn forget(agent: &mut Agent) -> Result<()> {
    if chat(agent).is_none() {
        return Ok(());
    }
    agent
        .usage_store()
        .clear_session_state(agent.session_id(), COMBO_STATE)
        .map_err(|e| anyhow!("clearing this chat's combo: {e}"))?;
    agent.leave_combo();
    agent.set_roles(roles(None));
    crate::endpoint::follow_fleet(agent);
    Ok(())
}

/// The user went back to a single model: new chats start on one too.
/// Best-effort, like remembering a model pick.
pub(crate) fn forget_default(ui: &Ui) {
    if let Err(e) = harness_runtime::models::set_selected_combo(None) {
        println!(
            "  {} {e}",
            ui.dim("couldn't save that choice, so new chats may still start on the combo:")
        );
    }
}

/// Apply `--combo` at startup, or bring a resumed chat back to its stage.
/// An interactive session started with no `--model` picks up the combo the
/// user last chose, as it picks up the last model.
pub(crate) async fn startup(
    agent: &mut Agent,
    given: Option<&str>,
    adopt_default: bool,
    ui: &Ui,
) -> Result<()> {
    // First, whatever the chat recorded: a chat resumed in plan mode stays
    // read-only even when `--combo` then puts it on another combo.
    restore(agent);
    if let Some(given) = given {
        let (combo, saved) = resolve(agent, given)?;
        return use_combo(agent, combo, saved, ui).await;
    }
    if chat(agent).is_some() {
        return Ok(());
    }
    if adopt_default {
        if let Some(combo) =
            harness_runtime::models::selected_combo().and_then(|name| files(agent).find(&name))
        {
            use_combo(agent, combo, true, ui).await?;
        }
    }
    Ok(())
}

/// Settle the stage for the turn about to run. `prompt` is the user's new
/// message when the turn has one: the plan check reads it.
pub(crate) async fn before_turn(agent: &mut Agent, prompt: Option<&str>, ui: &Ui) -> Result<()> {
    let Some(mut current) = chat(agent) else {
        return Ok(());
    };
    current.refresh(&files(agent));
    let was_planning = agent.plan_mode();
    let turn = current.next_turn(was_planning);
    if turn.stage == Stage::Plan && !current.combo.steps.includes(Stage::Plan) {
        bail!("Plan is off but this chat is read-only. Use /plan off to unlock it.");
    }
    if turn.stage == Stage::Review {
        bail!("Review only. Use /code-review to inspect the diff.");
    }
    if turn.stage == Stage::Plan && !agent.plan_mode() {
        agent.enter_plan_mode()?;
        record_plan_mode(agent)?;
    }
    let mut stage = turn.stage;
    let mut why = match stage {
        Stage::Fix => "fixing review findings",
        Stage::Plan => "plan mode on",
        _ => "back to implementing",
    };
    if let (true, Some(prompt)) = (turn.check_for_plan, prompt) {
        agent.set_roles(roles(Some(&current.combo)));
        // The terminal has no stop signal before a turn starts; the check is
        // bounded by its own timeout.
        let never = tokio_util::sync::CancellationToken::new();
        if agent.plan_check(prompt, &never).await == PlanVerdict::Plan {
            agent.enter_plan_mode()?;
            record_plan_mode(agent)?;
            stage = Stage::Plan;
            why = "this looks worth planning first; /plan off to skip";
        }
    }
    let entered = enter_stage(agent, &mut current, stage, why, ui).await;
    if entered.is_err() && stage == Stage::Plan && !was_planning {
        // Roll back only a lock acquired for this failed handoff.
        if let Some(gate) = agent.permission_gate() {
            gate.set_plan_mode(false);
        }
        record_plan_mode(agent)?;
    }
    entered
}

/// `/plan` just changed plan mode: move the combo with it. `approved` marks
/// the next turn as running an approved plan, so it isn't re-checked.
pub(crate) async fn after_plan_command(agent: &mut Agent, approved: bool, ui: &Ui) -> Result<()> {
    record_plan_mode(agent)?;
    let Some(mut current) = chat(agent) else {
        return Ok(());
    };
    let (stage, why) = if agent.plan_mode() {
        (Stage::Plan, "plan mode on")
    } else if approved {
        current.plan_approved = true;
        (Stage::Implement, "plan approved")
    } else {
        (current.combo.steps.starting_stage(false), "plan mode off")
    };
    enter_stage(agent, &mut current, stage, why, ui).await
}

/// The review and verify models for this chat's combo, when it has one.
pub(crate) fn review_models(agent: &Agent) -> Result<Option<harness_review::ReviewModels>> {
    let Some(current) = chat(agent) else {
        return Ok(None);
    };
    if !current.combo.steps.includes(Stage::Review) {
        bail!("Review is off. Enable it with /combo steps first.");
    }
    let models = harness_review::ReviewModels {
        review: stage_model(&current, Stage::Review),
        verify: stage_model(&current, Stage::Verify),
    };
    // The terminal holds one local server, the chat's. A reviewer on some
    // other local model would have nowhere to run.
    let serving = crate::local::serving().map(|(id, _, _)| id);
    for model in [&models.review.model, &models.verify.model] {
        if let Some(local_id) = crate::local::installed_local(model) {
            if serving.as_deref() != Some(local_id.as_str()) {
                bail!(
                    "the {} combo reviews on the local model {model}, which isn't the one \
                     this chat is running. In the terminal a review can use a local model only \
                     when the chat is on it; put the stage on a cloud model",
                    current.combo.name
                )
            }
        }
    }
    Ok(Some(models))
}

/// A review came back with `findings`: the combo moves to its fix stage for
/// the next turn.
pub(crate) async fn after_review(agent: &mut Agent, findings: usize, ui: &Ui) -> Result<()> {
    let Some(mut current) = chat(agent) else {
        return Ok(());
    };
    if findings == 0 || !current.combo.steps.includes(Stage::Fix) {
        return Ok(());
    }
    current.fix_next = true;
    let problems = if findings == 1 { "problem" } else { "problems" };
    let why = format!("review found {findings} {problems}");
    enter_stage(agent, &mut current, Stage::Fix, &why, ui).await
}

/// A fingerprint of the workspace's uncommitted changes, for a chat whose
/// combo may review them unasked. `None` for every other chat, so they
/// never pay for the diff.
pub(crate) fn watch_tree(agent: &Agent, unattended: bool) -> Option<u64> {
    let current = chat(agent)?;
    if !current.combo.steps.reviews_changes() || !(current.combo.auto || unattended) {
        return None;
    }
    // No repository: one fixed value, so "nothing to review" reads as
    // unchanged.
    Some(harness_review::tree_fingerprint(&workspace(agent)).unwrap_or(0))
}

/// What follows a turn that just finished.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Next {
    /// Nothing: back to the prompt.
    Wait,
    /// Run this prompt as the next turn.
    Turn(String),
    /// Review what the turn changed.
    Review,
}

/// How a chat's turns are being run, which settles what its combo may do
/// without asking and what reaching the dollar cap means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Run {
    /// Someone is at the prompt: a cap stop is said on screen, and they decide.
    Attended,
    /// A headless run. Only the exit code is sure to be read, so a cap stop is
    /// an error, unless the caller chose to spend past the cap.
    Unattended { ignore_cap: bool },
}

impl Run {
    fn unattended(self) -> bool {
        matches!(self, Run::Unattended { .. })
    }

    /// Whether the chat's combo may spend on `next`, given its dollar cap.
    pub(crate) fn may_spend(self, agent: &Agent, next: &str, ui: &Ui) -> Result<bool> {
        let Some(current) = chat(agent) else {
            return Ok(true);
        };
        if self == (Run::Unattended { ignore_cap: true }) {
            return Ok(true);
        }
        let Some(why) = over_cap(agent, &current) else {
            return Ok(true);
        };
        let what = format!("{next} ({} combo): {why}", current.combo.name);
        if self.unattended() {
            bail!("Incomplete: stopped before {what}. --ignore-cap runs past the cap");
        }
        println!("  {} {}", ui.red("■ stopped before"), ui.cream(&what));
        Ok(false)
    }
}

/// Why this combo's dollar cap rules out spending more, if it does. A cap is
/// a promise not to spend past a figure, so it also stops a run whose spend
/// can't be read or priced at all: carrying on would turn "unknown" into
/// "under the cap".
fn over_cap(agent: &Agent, current: &ChatCombo) -> Option<String> {
    let cap = current.combo.max_usd?;
    // `Ledger::spend` already turns its figure into a floor when a usage row
    // was lost, and `under_cap` refuses to read a floor as "under".
    let spend = crate::spend::Ledger::for_agent(agent)
        .ok_or_else(|| "this chat's spend isn't being recorded".to_string())
        .and_then(|ledger| {
            ledger
                .spend(crate::spend::Tokens::default())
                .map_err(|e| format!("its spend couldn't be read ({e})"))
        });
    match spend {
        Ok(spend) => spend
            .price
            .under_cap(cap)
            .err()
            .map(|stop| stop.explain(cap)),
        Err(e) => Some(format!("the cap is ${cap:.2} and {e}")),
    }
}

/// Decide what follows a finished turn (the rule itself is
/// [`follow_up`], shared with the desktop's host; this is the terminal
/// acting on it).
///
/// A plan-mode turn that left a plan on disk is announced; an auto combo
/// (or an unattended run, which has nobody to ask) approves it and runs it.
/// An implementing turn that changed the tree is followed by one review. A
/// turn that was cut short is followed by nothing.
pub(crate) async fn after_turn(
    agent: &mut Agent,
    changed_tree: bool,
    reviewed: &mut bool,
    run: Run,
    ui: &Ui,
) -> Result<Next> {
    let current = chat(agent);
    let root = workspace(agent);
    // The plan this turn's own tool calls wrote: never one another chat
    // saved in the same workspace, however recently.
    let plan = agent
        .plan_mode()
        .then(|| agent.plan_written_this_turn(&root))
        .flatten()
        .map(|path| harness_agent::plan_mode::display_plan(&root, &path));
    let follow = follow_up(
        current.as_ref(),
        TurnEnd {
            cut_short: agent.last_turn_cut_short(),
            plan_mode: agent.plan_mode(),
            wrote_plan: plan.is_some(),
            changed_tree,
            reviewed: *reviewed,
            unattended: run.unattended(),
        },
    );
    match (follow, current, plan) {
        (Follow::PlanReady { approve }, current, Some(path)) => {
            if current.is_none() || !approve {
                println!(
                    "  {} {}",
                    ui.brown("🗺 plan ready:"),
                    ui.cream(
                        &if current.is_some_and(|c| !c.combo.steps.includes(Stage::Implement)) {
                            format!("{path} — /plan show to read it · Implement is off")
                        } else {
                            format!("{path} — /plan show to read it, /plan approve to run it")
                        }
                    )
                );
                return Ok(Next::Wait);
            }
            if !run.may_spend(agent, "running the plan", ui)? {
                return Ok(Next::Wait);
            }
            let approved = agent.approve_plan(&root, Some(&path))?;
            println!(
                "  {} {}",
                ui.green("🗺 plan approved automatically:"),
                ui.cream(&approved.path)
            );
            after_plan_command(agent, true, ui).await?;
            Ok(Next::Turn(approved.prompt))
        }
        // Nobody is here to ask for the plan again: go on without one.
        (Follow::PlanMissing, _, _) if run.unattended() => {
            // Going on without a plan is spending too.
            if !run.may_spend(agent, "implementing without a plan", ui)? {
                return Ok(Next::Wait);
            }
            agent.leave_plan_mode()?;
            after_plan_command(agent, true, ui).await?;
            Ok(Next::Turn(NO_PLAN_PROMPT.to_string()))
        }
        (Follow::PlanMissing, _, _) => {
            println!(
                "  {} {}",
                ui.brown("🗺 no plan was written:"),
                ui.dim("the tree is still read-only — ask for the plan again, or /plan off")
            );
            Ok(Next::Wait)
        }
        (Follow::Review, Some(_), _) if run.may_spend(agent, "the review", ui)? => {
            *reviewed = true;
            Ok(Next::Review)
        }
        _ => Ok(Next::Wait),
    }
}

/// The per-stage cost table printed when an unattended combo run ends, so a
/// script (or an eval) can see what each stage cost. Goes to stderr: stdout
/// is the reply.
pub(crate) fn print_run_summary(agent: &Agent, ui: &Ui) {
    if chat(agent).is_none() {
        return;
    }
    let filter = harness_store::UsageFilter {
        tree: Some(agent.usage_session()),
        ..Default::default()
    };
    let report = crate::commands::usage::report(
        agent.usage_store(),
        &filter,
        harness_store::UsageGroup::Stage,
    );
    let rendered = report.and_then(|report| {
        crate::commands::usage::render_report(
            &report,
            harness_store::UsageGroup::Stage,
            crate::commands::usage::Format::Table,
            ui,
        )
    });
    match rendered {
        Ok(table) => eprint!("\n{table}"),
        Err(e) => eprintln!("couldn't read this run's spend: {e:#}"),
    }
}

// --- /combo -----------------------------------------------------------------

/// One row per stage: what it runs on and what that costs.
fn print_seats(current: &ChatCombo, ui: &Ui) {
    println!(
        "  {} {}",
        ui.brown(&format!("🐂 {}", current.combo.name)),
        ui.dim(if current.combo.auto {
            "· auto"
        } else {
            "· manual approvals"
        })
    );
    println!(
        "    {}  {}",
        ui.green(&current.combo.steps.joined(" → ")),
        ui.dim(if current.combo.smart_plan {
            "· plan only when needed · /combo steps to edit"
        } else {
            "/combo steps to edit"
        })
    );
    for stage in Stage::ALL {
        if !current.combo.steps.includes(stage) {
            continue;
        }
        let seat = current.seat(stage);
        let own = current
            .combo
            .spec(stage)
            .is_some_and(|spec| spec.model.is_some());
        let rate = crate::pricing::session_rate(&seat.model)
            .and_then(|r| crate::pricing::format_rate(&r))
            .unwrap_or_default();
        let mut notes: Vec<String> = Vec::new();
        if !own {
            notes.push(match stage.inherits() {
                Some(parent) => format!("same as {}", parent.name()),
                None => "the chat's model".to_string(),
            });
        }
        notes.extend(seat.effort.iter().map(|e| format!("{e} effort")));
        notes.extend(seat.tier.iter().cloned());
        if !rate.is_empty() {
            notes.push(rate);
        }
        let marker = if stage == current.stage { "▸" } else { " " };
        println!(
            "  {} {} {} {}",
            ui.green(marker),
            ui.cream(&format!("{:<10}", stage.name())),
            ui.accent(&format!("{:<28}", seat.model)),
            ui.dim(&notes.join(" · ")),
        );
    }
    if let Some(cap) = current.combo.max_usd {
        println!("    {}", ui.dim(&format!("auto runs stop at ${cap:.2}")));
    }
}

fn print_list(agent: &Agent, ui: &Ui) {
    for problem in files(agent).problems() {
        println!("  {} {}", ui.red("✗"), ui.dim(&problem));
    }
    let entries = files(agent).list();
    if entries.is_empty() {
        println!(
            "  {}",
            ui.dim("no combos yet — /combo new NAME plan=MODEL implement=MODEL")
        );
        return;
    }
    let current = chat(agent).map(|c| c.combo.name);
    for entry in entries {
        let mark = if current.as_deref() == Some(entry.combo.name.as_str()) {
            " ← this chat"
        } else {
            ""
        };
        let scope = match entry.scope {
            Scope::User => "",
            Scope::Project => " [project]",
        };
        println!(
            "  {} {}{}",
            ui.cream(&format!("{:<16}", entry.combo.name)),
            ui.dim(&entry.combo.summary()),
            ui.dim(&format!("{scope}{mark}")),
        );
    }
}

const STEP_STAGES: [Stage; 3] = [Stage::Plan, Stage::Implement, Stage::Review];

fn step_choices(current: Option<&ChatCombo>) -> [Choice; 3] {
    STEP_STAGES.map(|stage| {
        let model = current.map_or_else(|| "TBD".into(), |chat| chat.seat(stage).model);
        Choice::new(stage.name(), model)
    })
}

fn pick_steps(ui: &Ui, current: Option<&ChatCombo>) -> Result<Option<Steps>> {
    let defaults = Steps::default();
    let steps = current.map_or(&defaults, |chat| &chat.combo.steps);
    let checked = STEP_STAGES.map(|stage| steps.includes(stage));
    let prompt = if current.is_some() {
        "Keep at least one step."
    } else {
        "Choose at least one step. You'll pick models next."
    };
    let pick = picker::card::checklist(
        ui,
        "Combo steps",
        &format!("{prompt}\nReview adds verification and extra model calls."),
        &step_choices(current),
        &checked,
    )?;
    Ok(pick.map(|rows| Steps::parse(&rows.join("+"))).transpose()?)
}

fn builder_models(combo: &Combo, base: &str) -> Vec<(Stage, String)> {
    Stage::ALL
        .into_iter()
        .filter(|stage| combo.steps.includes(*stage))
        .map(|stage| (stage, combo.seat(stage, base).model))
        .collect()
}

fn model_family(id: &str, rows: &[ModelRow]) -> String {
    let title = rows
        .iter()
        .find(|r| r.id == id)
        .map(|r| r.title.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(id);
    let word = title
        .rsplit('/')
        .next()
        .unwrap_or(title)
        .split(|c: char| !c.is_alphanumeric())
        .find(|part| !part.is_empty())
        .unwrap_or_default();
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "Model".into(),
    }
}

fn suggested_name(seats: &[(Stage, String)], rows: &[ModelRow], taken: &[String]) -> String {
    let mut families: Vec<String> = Vec::new();
    for (_, id) in seats {
        let family = model_family(id, rows);
        if !families.iter().any(|f| f.eq_ignore_ascii_case(&family)) {
            families.push(family);
        }
    }
    if families.is_empty() {
        families.push("Combo".into());
    }
    // Share the character budget so even a long custom ID leaves space for
    // the other models and for a disambiguating number.
    let mut suffix = String::new();
    let mut number = 1;
    let mut part = Combo::MAX_NAME_CHARS;
    loop {
        let stem = families
            .iter()
            .map(|f| f.chars().take(part).collect::<String>())
            .collect::<Vec<_>>()
            .join(" + ");
        if stem.chars().count() + suffix.len() > Combo::MAX_NAME_CHARS && part > 1 {
            part -= 1;
            continue;
        }
        let name = format!("{stem}{suffix}");
        if !taken
            .iter()
            .any(|other| other.trim().eq_ignore_ascii_case(&name))
        {
            return name;
        }
        number += 1;
        suffix = format!(" {number}");
    }
}

fn inherited_choice(combo: &Combo, stage: Stage, base: &str) -> Choice {
    let parent = stage.inherits().filter(|&p| combo.steps.includes(p));
    match parent {
        // Plan is picked before the model it can inherit.
        Some(Stage::Implement) if stage == Stage::Plan => {
            Choice::new("same as implement", "choose that model next")
        }
        Some(parent) => Choice::new(
            format!(
                "same as {} ({})",
                parent.name(),
                combo.seat(parent, base).model
            ),
            "follow changes to that step",
        ),
        None => Choice::new(format!("the chat's model ({base})"), "no model override"),
    }
}

fn build_interactively(agent: &Agent, name: Option<&str>, ui: &Ui) -> Result<Option<Combo>> {
    let mut combo = Combo::blank(name.unwrap_or_default());
    if name.is_some() {
        combo.check()?;
    }
    if std::io::stdout().is_terminal() && std::io::stdin().is_terminal() {
        println!();
    }
    let Some(steps) = pick_steps(ui, None)? else {
        return Ok(None);
    };
    combo.steps = steps;
    let base = combo_base(agent);
    let rows = crate::commands::model::model_rows();
    for stage in Stage::ALL {
        if !combo.steps.includes(stage) {
            continue;
        }
        let inherited = inherited_choice(&combo, stage, &base);
        let keep = inherited.label.clone();
        let mut options = vec![inherited];
        options.extend(rows.iter().map(|r| {
            let price = crate::pricing::session_rate(&r.id)
                .and_then(|rate| crate::pricing::format_rate(&rate))
                .map(|p| format!(" · {p}"))
                .unwrap_or_else(|| {
                    if r.local {
                        " · free".into()
                    } else {
                        String::new()
                    }
                });
            Choice::new(r.id.clone(), format!("{}{price}", r.describe()))
        }));
        let question = format!("Which model {}?", stage.blurb());
        println!();
        let Some(picked) = picker::select_model(ui, stage.name(), &question, &options)? else {
            return Ok(None);
        };
        if !picked.trim().is_empty() && picked != keep {
            combo.set_model(stage, Some(picked));
        }
    }
    if name.is_some() {
        return Ok(Some(combo));
    }
    println!();
    name_combo(combo, &base, &rows, &files(agent), ui)
}

fn name_combo(
    mut combo: Combo,
    base: &str,
    rows: &[ModelRow],
    files: &Files,
    ui: &Ui,
) -> Result<Option<Combo>> {
    let seats = builder_models(&combo, base);
    let taken: Vec<_> = files.list().into_iter().map(|e| e.combo.name).collect();
    combo.name = suggested_name(&seats, rows, &taken);
    let mut help = vec![String::new()];
    help.extend(
        seats
            .iter()
            .map(|(stage, model)| format!("{} · {model}", stage.name())),
    );
    let summary_len = help.len();
    loop {
        let entered = picker::card_input(
            ui,
            &picker::CardInputSpec {
                header: "Model combo",
                title: "Name this combo",
                help: &help,
                prompt: "name ❯",
                initial: &combo.name,
                mask: false,
                collapse_label: "🐂 combo:",
            },
        )?
        .entered();
        let Some(entered) = entered else {
            return Ok(None);
        };
        combo.name = entered;
        help.truncate(summary_len);
        if let Err(error) = combo.check() {
            help.push(error.to_string());
        } else if files.find(&combo.name).is_some() {
            help.push("That name already exists. Choose a different name.".into());
        } else {
            return Ok(Some(combo));
        }
    }
}

const USAGE: &str = "usage: /combo [NAME | use NAME | off | list | show | new [NAME] [plan=MODEL …] \
    | steps [plan+implement+review] | stage STAGE | auto on|off | smart on|off | cap DOLLARS|off | rm NAME]";

/// `/combo`: pick, build, inspect or leave a combo.
pub(crate) async fn handle_repl(rest: Option<String>, agent: &mut Agent, ui: &Ui) -> Result<()> {
    crate::pricing::seed_from_disk();
    let rest = match rest {
        Some(arg) if !arg.trim().is_empty() => arg,
        _ => match pick(agent, ui)? {
            Some(arg) => arg,
            None => return Ok(()),
        },
    };
    let (word, tail) = match rest.trim().split_once(char::is_whitespace) {
        Some((word, tail)) => (word, tail.trim()),
        None => (rest.trim(), ""),
    };
    match (word.to_ascii_lowercase().as_str(), tail) {
        ("off" | "none", "") => leave(agent, ui).await,
        ("list" | "ls", "") => {
            print_list(agent, ui);
            Ok(())
        }
        ("show", "") => {
            match chat(agent) {
                Some(current) => print_seats(&current, ui),
                None => println!(
                    "  {}",
                    ui.dim("this chat isn't on a combo — /combo to pick one")
                ),
            }
            Ok(())
        }
        ("new", spec) => new_combo(agent, spec, ui).await,
        ("steps", value) => change_steps(agent, ui, value).await,
        ("stage", name) => {
            let stage = Stage::parse(name).ok_or_else(|| {
                anyhow!("`{name}` isn't a stage; stages are plan, implement, review, verify, fix")
            })?;
            move_to(agent, stage, ui).await
        }
        (mode @ ("auto" | "smart"), flag) => {
            let on = match flag.to_ascii_lowercase().as_str() {
                "on" | "yes" | "true" => true,
                "off" | "no" | "false" => false,
                _ => bail!("{USAGE}"),
            };
            edit_current(agent, ui, |combo| match mode {
                "smart" => combo.smart_plan = on,
                _ => combo.auto = on,
            })
        }
        ("cap", amount) => {
            let cap = match amount.trim_start_matches('$') {
                "off" | "none" => None,
                dollars => Some(
                    dollars
                        .parse::<f64>()
                        .map_err(|_| anyhow!("`{amount}` isn't a dollar amount"))?,
                ),
            };
            edit_current(agent, ui, |combo| combo.max_usd = cap)
        }
        ("rm" | "remove" | "delete", name) if !name.is_empty() => {
            let files = files(agent);
            let removed = files.remove(Scope::Project, name)? || files.remove(Scope::User, name)?;
            if removed {
                println!("  {} {}", ui.brown("🐂 removed:"), ui.cream(name));
            } else {
                println!(
                    "  {}",
                    ui.dim(&format!("there is no combo called `{name}`"))
                );
            }
            Ok(())
        }
        _ => {
            let name = if word.eq_ignore_ascii_case("use") && !tail.is_empty() {
                tail
            } else {
                rest.trim()
            };
            let (combo, saved) = resolve(agent, name)?;
            use_combo(agent, combo, saved, ui).await
        }
    }
}

/// Move the chat to `stage` by hand. Plan is plan mode (the tree locks),
/// implement leaves it, fix puts the next turn on the fix model. Review and
/// verify are not places a chat can sit: they run when a review is asked for.
async fn move_to(agent: &mut Agent, stage: Stage, ui: &Ui) -> Result<()> {
    let mut current = chat(agent).ok_or_else(|| anyhow!("this chat isn't on a combo"))?;
    if !current.combo.steps.includes(stage)
        && matches!(stage, Stage::Plan | Stage::Implement | Stage::Fix)
    {
        bail!(
            "{} is off. Use /combo steps to change the run.",
            stage.name()
        );
    }
    match stage {
        Stage::Review | Stage::Verify => bail!(
            "the {} stage runs when you ask for a code review (/code-review); a chat can be \
             moved to plan, implement or fix",
            stage.name()
        ),
        Stage::Plan => {
            agent.enter_plan_mode()?;
            return after_plan_command(agent, false, ui).await;
        }
        Stage::Implement | Stage::Fix => {}
    }
    if agent.plan_mode() {
        agent.leave_plan_mode()?;
        record_plan_mode(agent)?;
    }
    current.fix_next = stage == Stage::Fix;
    enter_stage(agent, &mut current, stage, "stage chosen", ui).await
}

async fn change_steps(agent: &mut Agent, ui: &Ui, value: &str) -> Result<()> {
    let mut current = chat(agent).ok_or_else(|| anyhow!("pick a combo first with /combo"))?;
    current.refresh(&files(agent));
    current.combo.steps = if value.is_empty() {
        let Some(steps) = pick_steps(ui, Some(&current))? else {
            return Ok(());
        };
        steps
    } else {
        Steps::parse(value)?
    };
    persist_edit(agent, &current)?;
    current.fix_next = false;
    let stage = current.combo.steps.starting_stage(agent.plan_mode());
    enter_stage(agent, &mut current, stage, "steps changed", ui).await?;
    print_seats(&current, ui);
    Ok(())
}

/// Change the chat's combo in place, and save it where it came from. An
/// unsaved combo came from nowhere: a saved one that shares its name is
/// somebody else's, and stays as it is.
fn edit_current(agent: &mut Agent, ui: &Ui, change: impl FnOnce(&mut Combo)) -> Result<()> {
    let mut current = chat(agent).ok_or_else(|| anyhow!("this chat isn't on a combo"))?;
    current.refresh(&files(agent));
    change(&mut current.combo);
    persist_edit(agent, &current)?;
    save(agent, &current)?;
    print_seats(&current, ui);
    Ok(())
}

fn persist_edit(agent: &Agent, current: &ChatCombo) -> Result<()> {
    current.combo.check()?;
    if current.saved {
        let files = files(agent);
        if let Some(entry) = files
            .list()
            .into_iter()
            .find(|e| e.combo.name.eq_ignore_ascii_case(&current.combo.name))
        {
            files.save(entry.scope, &current.combo)?;
        }
    }
    Ok(())
}

/// `/combo new [NAME] [plan=MODEL …] [--project]`.
async fn new_combo(agent: &mut Agent, spec: &str, ui: &Ui) -> Result<()> {
    let scope = if spec.split_whitespace().any(|w| w == "--project") {
        Scope::Project
    } else {
        Scope::User
    };
    let spec = spec.replace("--project", "");
    let spec = spec.trim();
    let (name, stages) = match spec.split_once(char::is_whitespace) {
        Some((name, stages)) if !name.contains('=') => (Some(name), stages.trim()),
        _ if !spec.is_empty() && !spec.contains('=') => (Some(spec), ""),
        _ => (None, spec),
    };
    let combo = if stages.is_empty() {
        match build_interactively(agent, name, ui)? {
            Some(combo) => combo,
            None => {
                println!("  {}", ui.dim("no combo made"));
                return Ok(());
            }
        }
    } else {
        let name = name.ok_or_else(|| {
            anyhow!("give the combo a name: /combo new NAME plan=MODEL implement=MODEL")
        })?;
        parse_inline(name, stages)?
    };
    files(agent).save(scope, &combo)?;
    println!(
        "  {} {} {}",
        ui.brown("🐂 saved:"),
        ui.cream(&combo.name),
        ui.dim(&combo.summary())
    );
    use_combo(agent, combo, true, ui).await
}

/// Shared by the cards and live completions. Keep the current and auto
/// markers first so a narrow list can't clip them off the end.
pub(crate) fn saved_choices(files: &Files, current: Option<&str>) -> Vec<Choice> {
    let mut entries = files.list();
    let active = |name: &str| current.is_some_and(|c| c.eq_ignore_ascii_case(name));
    entries.sort_by_key(|e| !active(&e.combo.name));
    entries
        .into_iter()
        .map(|entry| {
            let combo = entry.combo;
            let mut detail = Vec::new();
            if active(&combo.name) {
                detail.push("current".to_string());
            }
            if combo.auto {
                detail.push("auto".to_string());
            }
            if entry.scope == Scope::Project {
                detail.push("project".to_string());
            }
            let steps = [Stage::Plan, Stage::Implement, Stage::Review]
                .into_iter()
                .filter(|stage| combo.steps.includes(*stage))
                .map(|stage| format!("{} {}", stage.name(), combo.seat(stage, "chat model").model))
                .collect::<Vec<_>>();
            detail.push(steps.join(" → "));
            Choice::new(combo.name, detail.join(" · "))
        })
        .collect()
}

pub(crate) const NEW: &str = "+ New combo…";
pub(crate) const OFF: &str = "Back to one model";
const STEPS: &str = "Edit combo steps…";
pub(crate) const PREFIX: &str = "Combo · ";

pub(crate) fn is_menu_label(label: &str) -> bool {
    label.starts_with(PREFIX) || matches!(label, NEW | STEPS | OFF)
}

pub(crate) fn menu(agent: &Agent, current: Option<&ChatCombo>) -> Vec<Choice> {
    let name = current.filter(|c| c.saved).map(|c| c.combo.name.as_str());
    let mut options = saved_choices(&files(agent), name);
    for row in &mut options {
        row.label.insert_str(0, PREFIX);
    }
    options.push(Choice::new(NEW, "choose steps and a model for each"));
    if let Some(current) = current {
        options.push(Choice::new(STEPS, current.combo.steps.joined(" → ")));
        options.push(Choice::new(OFF, &current.base_model));
    }
    options
}

/// Labels for actions are distinct from saved names, even a combo named "off".
pub(crate) fn menu_argument(answer: &str, options: &[Choice]) -> Option<String> {
    // The free-text row also accepts a bare combo name. An exact model
    // label wins, just as it does in the live composer.
    let label = if options.iter().any(|row| row.label == answer) {
        answer
    } else {
        let wanted = format!("{PREFIX}{answer}");
        &options
            .iter()
            .find(|row| row.label.eq_ignore_ascii_case(&wanted))?
            .label
    };
    match label {
        NEW => Some("new".into()),
        OFF => Some("off".into()),
        STEPS => Some("steps".into()),
        _ => label.strip_prefix(PREFIX).map(|name| format!("use {name}")),
    }
}

fn pick(agent: &Agent, ui: &Ui) -> Result<Option<String>> {
    let current = chat(agent);
    let options = menu(agent, current.as_ref());
    let question = match &current {
        Some(c) => format!(
            "Current combo: {} · {} on {}",
            c.combo.name,
            c.stage.name(),
            agent.model()
        ),
        None => "Choose a combo for this chat and new chats, or type its name.".to_string(),
    };
    let Some(picked) = picker::select(ui, "Model combo", &question, &options, false)? else {
        if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
            match &current {
                Some(current) => print_seats(current, ui),
                None => print_list(agent, ui),
            }
        }
        return Ok(None);
    };
    Ok(picked
        .into_iter()
        .next()
        .map(|label| menu_argument(&label, &options).unwrap_or_else(|| format!("use {label}"))))
}

/// The combo run around one headless prompt: plan (when enabled),
/// approve, implement, review, fix. Returns the prompt to run next, or
/// `None` when the run is over. `review` runs the review pipeline.
pub(crate) struct Unattended {
    watch: Option<u64>,
    reviewed: bool,
    run: Run,
}

impl Unattended {
    pub(crate) fn begin(agent: &Agent, run: Run) -> Self {
        Unattended {
            watch: watch_tree(agent, true),
            reviewed: false,
            run,
        }
    }

    /// What follows the turn that just finished.
    pub(crate) async fn next(&mut self, agent: &mut Agent, ui: &Ui) -> Result<Next> {
        let changed = self.watch.is_some() && watch_tree(agent, true) != self.watch;
        let next = after_turn(agent, changed, &mut self.reviewed, self.run, ui).await?;
        // Each turn is judged on what it changed itself: a plan file written
        // while planning is not an implementation to review.
        self.watch = watch_tree(agent, true);
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::Arc;

    use harness_agent::AgentConfig;
    use harness_llm::OxenClient;
    use harness_store::{HistoryStore, SessionMeta};
    use harness_tools::ToolRegistry;

    #[test]
    fn a_stage_rule_fits_its_width_and_always_names_the_model() {
        let ui = Ui::plain();
        let rule = |width| stage_rule(&ui, "plan", "planner", "worth planning first", width);
        let wide = rule(60);
        assert!(wide.starts_with("  ── plan on planner ───"), "{wide}");
        assert!(wide.ends_with("─ worth planning first"), "{wide}");
        for width in [60, 44, 43, 42, 41, 40, 30, 22] {
            let line = rule(width);
            assert!(line.contains("plan on planner"), "{width}: {line}");
            assert!(
                crate::width::str_width(&line) <= width.max(23),
                "{width}: {line}"
            );
        }
        assert!(!rule(30).contains("worth"), "the reason goes first");
    }

    const HEADLESS: Run = Run::Unattended { ignore_cap: false };

    fn agent_in(workspace: &Path) -> Agent {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = store
            .create_session(&SessionMeta {
                model: "chat-model".into(),
                workspace: workspace.display().to_string(),
                ..Default::default()
            })
            .unwrap();
        Agent::new(
            OxenClient::new("http://127.0.0.1:1", "k", "chat-model"),
            ToolRegistry::new(),
            store,
            session,
            AgentConfig {
                system_prompt: None,
                model: "chat-model".into(),
                attachment_root: Some(workspace.to_path_buf()),
                ..AgentConfig::default()
            },
        )
        .unwrap()
    }

    fn on_combo(agent: &Agent, spec: &str) -> ChatCombo {
        let chat = ChatCombo::new(parse_inline("t", spec).unwrap(), "chat-model", false);
        save(agent, &chat).unwrap();
        chat
    }

    #[test]
    fn only_new_combos_show_pending_step_models() {
        let descriptions = |current| step_choices(current).map(|row| row.description);
        assert_eq!(descriptions(None), ["TBD", "TBD", "TBD"]);
        let combo = parse_inline("Team", "plan=planner,implement=coder").unwrap();
        let chat = ChatCombo::new(combo, "chat-model", true);
        assert_eq!(descriptions(Some(&chat)), ["planner", "coder", "coder"]);
    }

    #[test]
    fn builder_only_previews_inherited_models_once_known() {
        let mut combo = Combo::blank("");
        let plan = inherited_choice(&combo, Stage::Plan, "chat-model");
        assert_eq!(plan.label, "same as implement");
        assert!(plan.description.contains("next"));
        combo.steps = Steps::parse("plan").unwrap();
        assert!(inherited_choice(&combo, Stage::Plan, "chat-model")
            .label
            .contains("chat-model"));
        combo.steps = Steps::parse("implement+review").unwrap();
        combo.set_model(Stage::Implement, Some("coder".into()));
        assert!(inherited_choice(&combo, Stage::Review, "chat-model")
            .label
            .contains("coder"));
    }

    #[test]
    fn name_uses_enabled_models_in_stage_order_and_collapses_inheritance() {
        let mut combo = Combo::blank("");
        combo.set_model(Stage::Plan, Some("gemini-4-neon".into()));
        combo.set_model(Stage::Review, Some("ignored".into()));
        let rows = [ModelRow {
            id: "deepseek-v4".into(),
            title: "DeepSeek V4".into(),
            source: "cloud".into(),
            local: false,
        }];
        let seats = builder_models(&combo, "deepseek-v4");
        assert_eq!(suggested_name(&seats, &rows, &[]), "Gemini + DeepSeek");
        combo.set_model(Stage::Plan, None);
        combo.set_model(Stage::Implement, Some("deepseek-v4".into()));
        combo.steps = Steps::parse("plan+implement+review").unwrap();
        combo.set_model(Stage::Review, Some("org/claude-opus-5".into()));
        let seats = builder_models(&combo, "chat");
        assert_eq!(seats.len(), 5);
        assert_eq!(seats[0].1, "deepseek-v4");
        assert_eq!(suggested_name(&seats, &rows, &[]), "DeepSeek + Claude");
    }

    #[test]
    fn a_short_model_does_not_reduce_the_space_for_the_others() {
        let seats = Stage::ALL
            .into_iter()
            .zip(["Gemini", "DeepSeek", "GPT", "Kimi", "Claude"].map(String::from))
            .collect::<Vec<_>>();
        assert_eq!(
            suggested_name(&seats, &[], &[]),
            "Gemini + DeepSeek + GPT + Kimi + Claude"
        );
    }

    #[test]
    fn a_suggested_name_is_valid_and_does_not_replace_a_saved_combo() {
        let seats = [
            (Stage::Plan, "planner".into()),
            (Stage::Implement, "coder".into()),
        ];
        let taken = ["planner + coder".into(), "Planner + Coder 2".into()];
        assert_eq!(suggested_name(&seats, &[], &taken), "Planner + Coder 3");
        let long = [
            (Stage::Plan, "界".repeat(60)),
            (Stage::Implement, "org/coder,=v2".into()),
        ];
        let first = suggested_name(&long, &[], &[]);
        let second = suggested_name(&long, &[], std::slice::from_ref(&first));
        assert_ne!(first, second);
        assert!(second.contains("Coder"));
        Combo::blank(first).check().unwrap();
        Combo::blank(second).check().unwrap();
    }

    #[test]
    fn combo_picker_marks_the_active_project_combo_and_previews_enabled_steps() {
        let ws = tempfile::tempdir().unwrap();
        let agent = agent_in(ws.path());
        let files = files(&agent);
        for name in ["other", "Team"] {
            files
                .save(
                    Scope::Project,
                    &parse_inline(
                        name,
                        "plan=planner,implement=coder,review=finder,steps=plan+implement,auto",
                    )
                    .unwrap(),
                )
                .unwrap();
        }
        let choices = saved_choices(&files, Some("team"));
        assert_eq!(choices[0].label, "Team");
        let detail = &choices[0].description;
        for word in ["current", "project", "auto", "planner", "coder"] {
            assert!(detail.contains(word), "{detail}");
        }
        assert!(!detail.contains("finder"));
        assert!(!choices[1].description.contains("current"));
    }

    #[test]
    fn card_actions_are_distinct_from_combo_names_and_model_ids() {
        let ws = tempfile::tempdir().unwrap();
        let agent = agent_in(ws.path());
        let off = Combo::blank("off");
        files(&agent).save(Scope::Project, &off).unwrap();
        let current = ChatCombo::new(off, "original", true);
        let options = menu(&agent, Some(&current));
        let args: Vec<_> = options
            .iter()
            .filter_map(|row| menu_argument(&row.label, &options))
            .collect();
        assert_eq!(args, ["use off", "new", "steps", "off"]);
        assert_eq!(options.last().unwrap().description, "original");
        assert_eq!(menu_argument("off", &options).as_deref(), Some("use off"));
    }

    #[test]
    fn a_name_resolves_to_a_saved_combo_or_a_one_line_spec_or_says_what_exists() {
        let ws = tempfile::tempdir().unwrap();
        let agent = agent_in(ws.path());
        files(&agent)
            .save(
                Scope::Project,
                &parse_inline("team", "plan=a,implement=b").unwrap(),
            )
            .unwrap();

        let (inline, saved) = resolve(&agent, "plan=x,implement=y").unwrap();
        assert_eq!((inline.name.as_str(), saved), (INLINE_NAME, false));
        let error = resolve(&agent, "nope").unwrap_err().to_string();
        assert!(error.contains("no combo called `nope`"), "{error}");
    }

    #[tokio::test]
    async fn an_unattended_run_with_no_plan_file_leaves_plan_mode_and_carries_on() {
        let ws = tempfile::tempdir().unwrap();
        let mut agent = agent_in(ws.path());
        on_combo(&agent, "plan=chat-model");
        let mut reviewed = false;
        // Not in plan mode, nothing changed: nothing follows.
        let next = after_turn(&mut agent, false, &mut reviewed, HEADLESS, &Ui::plain())
            .await
            .unwrap();
        assert_eq!(next, Next::Wait);
    }

    #[tokio::test]
    async fn smart_planning_is_opt_in_and_independent_of_auto_approval() {
        let ws = tempfile::tempdir().unwrap();
        let mut agent = gated_agent_in(ws.path());
        let ui = Ui::plain();
        on_combo(&agent, "implement=chat-model,auto");
        for (flag, expected) in [("on", Stage::Implement), ("off", Stage::Plan)] {
            handle_repl(Some(format!("smart {flag}")), &mut agent, &ui)
                .await
                .unwrap();
            before_turn(&mut agent, Some("task"), &ui).await.unwrap();
            let current = chat(&agent).unwrap();
            assert_eq!(current.stage, expected);
            assert!(current.combo.auto);
        }
    }

    #[tokio::test]
    async fn changing_steps_keeps_the_models_and_respects_the_plan_lock() {
        let ws = tempfile::tempdir().unwrap();
        let mut agent = gated_agent_in(ws.path());
        let ui = Ui::plain();
        on_combo(&agent, "implement=chat-model,review=costly,auto");
        handle_repl(Some("steps plan".into()), &mut agent, &ui)
            .await
            .unwrap();
        before_turn(&mut agent, Some("propose changes"), &ui)
            .await
            .unwrap();
        assert!(agent.plan_mode());
        assert!(review_models(&agent).is_err());
        assert!(watch_tree(&agent, true).is_none());
        handle_repl(Some("steps implement".into()), &mut agent, &ui)
            .await
            .unwrap();
        assert!(before_turn(&mut agent, Some("edit"), &ui).await.is_err());
        assert!(agent.plan_mode());
        agent.leave_plan_mode().unwrap();
        before_turn(&mut agent, Some("edit"), &ui).await.unwrap();
        let current = chat(&agent).unwrap();
        assert_eq!(current.stage, Stage::Implement);
        assert_eq!(current.seat(Stage::Review).model, "costly");
    }

    #[tokio::test]
    async fn a_changed_tree_is_reviewed_once_and_findings_are_fixed_once() {
        let ws = tempfile::tempdir().unwrap();
        let mut agent = agent_in(ws.path());
        on_combo(
            &agent,
            "implement=chat-model,review=chat-model,steps=implement+review,auto",
        );
        let ui = Ui::plain();
        let mut reviewed = false;

        let next = after_turn(&mut agent, true, &mut reviewed, Run::Attended, &ui)
            .await
            .unwrap();
        assert_eq!(next, Next::Review);
        assert!(reviewed);

        // The review found problems: one fix turn, on the fix stage.
        assert_eq!(
            fix_prompt(&agent, Run::Attended, &ui).unwrap(),
            None,
            "nothing to fix yet"
        );
        after_review(&mut agent, 2, &ui).await.unwrap();
        assert_eq!(
            fix_prompt(&agent, Run::Attended, &ui).unwrap().as_deref(),
            Some(AUTO_FIX_PROMPT)
        );
        before_turn(&mut agent, Some(AUTO_FIX_PROMPT), &ui)
            .await
            .unwrap();
        assert_eq!(agent.usage_tags().stage, "fix");
        assert_eq!(chat(&agent).unwrap().stage, Stage::Fix);

        // The fix turn changed the tree too, but nothing is reviewed again.
        let next = after_turn(&mut agent, true, &mut reviewed, Run::Attended, &ui)
            .await
            .unwrap();
        assert_eq!(next, Next::Wait);
        // And the turn after that is back on implement.
        before_turn(&mut agent, Some("thanks"), &ui).await.unwrap();
        assert_eq!(agent.usage_tags().stage, "implement");
    }

    struct NeverAsk;

    #[async_trait::async_trait]
    impl harness_permissions::CommandApprover for NeverAsk {
        async fn approve(
            &self,
            _request: &harness_permissions::ApprovalRequest,
        ) -> Result<Option<harness_permissions::ApprovalDecision>, String> {
            Ok(Some(harness_permissions::ApprovalDecision::Deny))
        }
    }

    /// An agent with a permission gate, so plan mode can lock its tree.
    fn gated_agent_in(workspace: &Path) -> Agent {
        gated_agent_at("http://127.0.0.1:1", workspace)
    }

    /// [`gated_agent_in`], with its model calls going to `url`.
    fn gated_agent_at(url: &str, workspace: &Path) -> Agent {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = store
            .create_session(&SessionMeta {
                model: "chat-model".into(),
                workspace: workspace.display().to_string(),
                ..Default::default()
            })
            .unwrap();
        Agent::new(
            OxenClient::new(url, "k", "chat-model"),
            ToolRegistry::default_for_workspace(
                harness_tools::sandbox::Workspace::new(workspace).unwrap(),
            ),
            store,
            session,
            AgentConfig {
                system_prompt: None,
                model: "chat-model".into(),
                attachment_root: Some(workspace.to_path_buf()),
                permissions: Some(Arc::new(harness_permissions::PermissionGate::new(
                    workspace,
                    Arc::new(NeverAsk),
                ))),
                ..AgentConfig::default()
            },
        )
        .unwrap()
    }

    #[tokio::test]
    async fn moving_by_hand_goes_where_it_says_or_says_why_not() {
        let ws = tempfile::tempdir().unwrap();
        let mut agent = gated_agent_in(ws.path());
        on_combo(&agent, "implement=chat-model");
        let ui = Ui::plain();

        // Plan is plan mode: the tree locks, and the lock is recorded where
        // the desktop reads it.
        move_to(&mut agent, Stage::Plan, &ui).await.unwrap();
        assert!(agent.plan_mode());
        assert_eq!(chat(&agent).unwrap().stage, Stage::Plan);
        let recorded: Option<bool> = agent
            .usage_store()
            .session_state(agent.session_id(), PLAN_MODE_STATE)
            .unwrap();
        assert_eq!(recorded, Some(true));
        // The turn that follows stays on plan instead of snapping back.
        before_turn(&mut agent, Some("write the plan"), &ui)
            .await
            .unwrap();
        assert_eq!(agent.usage_tags().stage, "plan");

        // Implement unlocks it again.
        move_to(&mut agent, Stage::Implement, &ui).await.unwrap();
        assert!(!agent.plan_mode());
        let recorded: Option<bool> = agent
            .usage_store()
            .session_state(agent.session_id(), PLAN_MODE_STATE)
            .unwrap();
        assert_eq!(recorded, None);

        // Review and verify aren't places a chat can sit.
        let error = move_to(&mut agent, Stage::Review, &ui).await.unwrap_err();
        assert!(error.to_string().contains("/code-review"), "{error}");
        assert_eq!(chat(&agent).unwrap().stage, Stage::Implement);
    }

    #[tokio::test]
    async fn a_chat_left_planning_elsewhere_comes_back_locked() {
        let ws = tempfile::tempdir().unwrap();
        let mut agent = gated_agent_in(ws.path());
        // What the desktop records when its Plan button is on.
        agent
            .usage_store()
            .save_session_state(agent.session_id(), PLAN_MODE_STATE, &true)
            .unwrap();
        assert!(!agent.plan_mode());
        restore(&mut agent);
        assert!(agent.plan_mode());
    }

    #[tokio::test]
    async fn resuming_with_a_combo_keeps_a_planning_chat_locked() {
        let ws = tempfile::tempdir().unwrap();
        let mut agent = gated_agent_in(ws.path());
        agent
            .usage_store()
            .save_session_state(agent.session_id(), PLAN_MODE_STATE, &true)
            .unwrap();
        // `--resume ID --combo …`: the combo is applied to a chat that was
        // left read-only, and must not unlock it on the way.
        startup(
            &mut agent,
            Some("plan=chat-model,implement=chat-model"),
            false,
            &Ui::plain(),
        )
        .await
        .unwrap();
        assert!(agent.plan_mode());
        assert_eq!(chat(&agent).unwrap().stage, Stage::Plan);
    }

    #[tokio::test]
    async fn a_chat_that_was_not_planning_does_not_inherit_the_last_chats_lock() {
        let ws = tempfile::tempdir().unwrap();
        let mut agent = gated_agent_in(ws.path());
        // The gate is shared across a mid-session /resume: the chat just
        // left was planning, this one never was.
        agent.permission_gate().unwrap().set_plan_mode(true);
        restore(&mut agent);
        assert!(!agent.plan_mode());
    }

    /// Tokens on a model nothing has a rate for: never "under the cap".
    fn spend_unpriced(agent: &Agent) {
        agent
            .usage_store()
            .record_model_usage_detailed(
                "no-rate-model-7f3",
                "oxen_cloud",
                1000,
                100,
                &harness_store::UsageDetail {
                    session_id: agent.session_id(),
                    kind: "turn",
                    ..Default::default()
                },
            )
            .unwrap();
    }

    #[tokio::test]
    async fn a_headless_run_stopped_by_its_cap_fails_unless_told_to_ignore_it() {
        let ws = tempfile::tempdir().unwrap();
        let ui = Ui::plain();
        let past = Run::Unattended { ignore_cap: true };

        // The planner spent, and wrote no plan.
        let mut agent = gated_agent_in(ws.path());
        on_combo(
            &agent,
            "plan=chat-model,implement=chat-model,review=chat-model,max=5",
        );
        agent.enter_plan_mode().unwrap();
        spend_unpriced(&agent);
        let error = after_turn(&mut agent, false, &mut false, HEADLESS, &ui)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("implementing without a plan"), "{error}");
        assert!(error.contains("--ignore-cap"), "{error}");
        assert!(agent.plan_mode(), "the tree stays locked");
        let next = after_turn(&mut agent, false, &mut false, past, &ui)
            .await
            .unwrap();
        assert_eq!(next, Next::Turn(NO_PLAN_PROMPT.to_string()));

        // It implemented: the review is next.
        let mut reviewed = false;
        let error = after_turn(&mut agent, true, &mut reviewed, HEADLESS, &ui)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("the review"), "{error}");
        assert!(!reviewed);
        let next = after_turn(&mut agent, true, &mut reviewed, past, &ui)
            .await
            .unwrap();
        assert_eq!(next, Next::Review);

        // The review found problems: the fix is next.
        after_review(&mut agent, 1, &ui).await.unwrap();
        let error = fix_prompt(&agent, HEADLESS, &ui).unwrap_err().to_string();
        assert!(error.contains("fixing the findings"), "{error}");
        assert!(fix_prompt(&agent, past, &ui).unwrap().is_some());
    }

    #[tokio::test]
    async fn a_run_that_finished_its_work_is_not_failed_by_the_cap() {
        let ws = tempfile::tempdir().unwrap();
        let mut agent = agent_in(ws.path());
        on_combo(&agent, "implement=chat-model,max=5");
        spend_unpriced(&agent);
        // Nothing is left to spend on, so there is nothing to stop.
        let next = after_turn(&mut agent, false, &mut false, HEADLESS, &Ui::plain())
            .await
            .unwrap();
        assert_eq!(next, Next::Wait);
    }

    #[tokio::test]
    async fn a_cap_stops_a_run_whose_spend_cant_be_priced() {
        let ws = tempfile::tempdir().unwrap();
        let mut agent = agent_in(ws.path());
        on_combo(&agent, "implement=chat-model,review=chat-model,auto,max=5");
        spend_unpriced(&agent);
        let mut reviewed = false;
        let next = after_turn(&mut agent, true, &mut reviewed, Run::Attended, &Ui::plain())
            .await
            .unwrap();
        // Unknown spend is not "under the cap": no review is started.
        assert_eq!(next, Next::Wait);
        assert!(!reviewed);
    }

    #[tokio::test]
    async fn a_gated_combo_never_reviews_or_approves_by_itself() {
        let ws = tempfile::tempdir().unwrap();
        let mut agent = agent_in(ws.path());
        on_combo(&agent, "implement=chat-model");
        let mut reviewed = false;
        let next = after_turn(&mut agent, true, &mut reviewed, Run::Attended, &Ui::plain())
            .await
            .unwrap();
        assert_eq!(next, Next::Wait);
        assert!(watch_tree(&agent, false).is_none(), "no diff is taken");
    }

    fn answers(server: &mut mockito::Server, marker: &str) -> mockito::Mock {
        let line = |value: serde_json::Value| format!("data: {value}\n\n");
        server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex(marker.into()))
            .with_header("content-type", "text/event-stream")
            .with_body(format!(
                "{}{}data: [DONE]\n\n",
                line(serde_json::json!({
                    "choices": [{"index": 0, "delta": {"content": "ok"}, "finish_reason": "stop"}]
                })),
                line(serde_json::json!({
                    "choices": [],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 1, "total_tokens": 11}
                })),
            ))
    }

    #[tokio::test]
    async fn a_stacked_message_settles_its_own_stage() {
        let ws = tempfile::tempdir().unwrap();
        let mut server = mockito::Server::new_async().await;
        let replies = answers(&mut server, "chat-model")
            .expect(2)
            .create_async()
            .await;
        let mut agent = gated_agent_at(&server.url(), ws.path());
        // A review just found problems: one turn on the fix stage, no more.
        let mut current = on_combo(&agent, "implement=chat-model,review=chat-model");
        current.stage = Stage::Fix;
        current.fix_next = true;
        save(&agent, &current).unwrap();
        let mut queue = crate::queue::MessageQueue::default();
        queue.add("now something else");

        crate::turn::run_turn_and_drain(
            &mut agent,
            crate::turn::TurnRequest::Prompt("fix 1 and 2".into()),
            &Ui::plain(),
            &mut queue,
            &mut String::new(),
        )
        .await
        .unwrap();
        replies.assert_async().await;
        assert!(queue.is_empty());
        let stages: Vec<String> = agent
            .usage_store()
            .usage_calls(&harness_store::UsageFilter::default())
            .unwrap()
            .into_iter()
            .map(|call| call.stage)
            .collect();
        assert_eq!(stages, ["fix", "plan"]);
    }

    /// Run a task whose check always fails, on a combo over its cap.
    async fn run_failing_check(flags: &[&str], expected_turns: usize) {
        use clap::Parser;
        let ws = tempfile::tempdir().unwrap();
        let mut server = mockito::Server::new_async().await;
        let turns = answers(&mut server, "chat-model")
            .expect(expected_turns)
            .create_async()
            .await;
        let mut agent = gated_agent_at(&server.url(), ws.path());
        agent
            .permission_gate()
            .unwrap()
            .set_session_mode(harness_permissions::PermissionMode::Bypass);
        // Nothing prices this model, so the spend can't be shown to be under.
        on_combo(&agent, "implement=chat-model,steps=implement,max=5");
        let base = ["oxen-harness", "-p", "x", "--coding", "--verify", "exit 3"];
        let args = crate::Args::parse_from(base.iter().chain(flags));
        let code = crate::commands::print::run(
            &mut agent,
            &Ui::plain(),
            "do the task".into(),
            &args,
            ws.path(),
        )
        .await;
        assert_eq!(code, 1);
        turns.assert_async().await;
    }

    #[tokio::test]
    async fn a_repair_waits_behind_the_cap_like_any_other_turn() {
        // The task itself, and not the repair.
        run_failing_check(&[], 1).await;
        run_failing_check(&["--ignore-cap"], 2).await;
    }

    #[test]
    fn editing_an_unsaved_combo_leaves_a_saved_one_of_the_same_name_alone() {
        let ws = tempfile::tempdir().unwrap();
        let mut agent = agent_in(ws.path());
        let ui = Ui::plain();
        let theirs = parse_inline(INLINE_NAME, "plan=a,implement=b").unwrap();
        files(&agent).save(Scope::Project, &theirs).unwrap();

        // `--combo implement=…` runs under the same name, from its own copy.
        let mine = parse_inline(INLINE_NAME, "implement=chat-model").unwrap();
        let mut chat_state = ChatCombo::new(mine, "chat-model", false);
        save(&agent, &chat_state).unwrap();
        edit_current(&mut agent, &ui, |combo| combo.max_usd = Some(5.0)).unwrap();
        assert_eq!(files(&agent).find(INLINE_NAME), Some(theirs.clone()));
        assert_eq!(chat(&agent).unwrap().combo.max_usd, Some(5.0));

        // Picked from the saved ones, the edit does reach the file.
        chat_state.combo = theirs;
        chat_state.saved = true;
        save(&agent, &chat_state).unwrap();
        edit_current(&mut agent, &ui, |combo| combo.auto = true).unwrap();
        assert!(files(&agent).find(INLINE_NAME).unwrap().auto);
    }

    #[tokio::test]
    async fn picking_one_model_leaves_the_combo_and_untags_the_spend() {
        let ws = tempfile::tempdir().unwrap();
        let mut agent = agent_in(ws.path());
        on_combo(&agent, "implement=chat-model");
        restore(&mut agent);
        assert_eq!(agent.usage_tags().combo, "t");
        forget(&mut agent).unwrap();
        assert!(chat(&agent).is_none());
        assert_eq!(agent.usage_tags(), &harness_agent::UsageTags::default());
    }
}
