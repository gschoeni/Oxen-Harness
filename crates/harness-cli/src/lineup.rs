//! Lineups in the terminal: `/lineup`, `--lineup`, and the stage logic around
//! every turn.
//!
//! The rules (which model a stage runs on, which stage a turn runs in) come
//! from [`harness_runtime::lineups`], and the chat's lineup lives in the same
//! `session_state` slot the desktop uses, so a chat put on a lineup in one
//! front end is on it in the other. What is here is the terminal's side:
//! swapping this process's one agent between models, and saying so.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{anyhow, bail, Result};
use harness_agent::{Agent, ModelRoles, PlanVerdict, StageModel};
use harness_runtime::lineups::{parse_inline, ChatLineup, Files, Lineup, Scope, Stage};
use harness_store::{LINEUP_STATE, MODE_CLOUD};

use crate::picker::{self, Choice};
use crate::theme::Ui;

/// The name an unsaved `--lineup plan=…` runs under.
const INLINE_NAME: &str = "inline";

/// The prompt an unattended run's fix turn uses after a review found problems.
const AUTO_FIX_PROMPT: &str = "Fix every finding in the review above that is marked CONFIRMED. \
    For a finding marked PLAUSIBLE, check it against the code first and fix it only if it is \
    real. When you are done, say which findings you fixed, which you left and why, and how you \
    checked each fix.";

/// What a run with nobody to approve a plan tells the model when plan mode
/// ended with no plan on disk.
const NO_PLAN_PROMPT: &str = "No plan file was written, and nobody is here to approve one. \
    Carry out the task now, following the approach you just described.";

/// The workspace this chat's agent is rooted in.
pub(crate) fn workspace_of(agent: &Agent) -> PathBuf {
    workspace(agent)
}

/// After a review an auto lineup ran: the prompt for its one fix turn, when
/// the review found problems and the lineup's cap allows spending on them.
pub(crate) fn fix_prompt(agent: &Agent, ui: &Ui) -> Option<String> {
    let current = chat(agent)?;
    (current.stage == Stage::Fix
        && current.fix_next
        && !over_cap(agent, &current, "fixing the findings", ui))
    .then(|| AUTO_FIX_PROMPT.to_string())
}

fn workspace(agent: &Agent) -> PathBuf {
    agent
        .config()
        .attachment_root
        .clone()
        .unwrap_or_else(|| PathBuf::from("."))
}

fn files(agent: &Agent) -> Files {
    Files::for_workspace(Some(&workspace(agent)))
}

/// The lineup this chat runs, if any.
pub(crate) fn chat(agent: &Agent) -> Option<ChatLineup> {
    agent
        .usage_store()
        .session_state(agent.session_id(), LINEUP_STATE)
        .ok()
        .flatten()
}

fn save(agent: &Agent, chat: &ChatLineup) -> Result<()> {
    agent
        .usage_store()
        .save_session_state(agent.session_id(), LINEUP_STATE, chat)
        .map_err(|e| anyhow!("recording this chat's lineup: {e}"))
}

fn stage_model(chat: &ChatLineup, stage: Stage) -> StageModel {
    let seat = chat.seat(stage);
    StageModel {
        stage: stage.name().to_string(),
        model: seat.model,
        effort: seat.effort,
        tier: seat.tier,
    }
}

fn roles(lineup: Option<&Lineup>) -> ModelRoles {
    let limits = harness_runtime::limits::load();
    let utility = lineup.map(|l| l.utility.clone()).unwrap_or_default();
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
    harness_agent::Endpoints::new(|model| {
        let serving = crate::local::serving();
        if let Some(local_id) = crate::local::installed_local(model) {
            let (id, base_url, context) = serving.filter(|(id, _, _)| *id == local_id)?;
            return Some(harness_agent::ModelEndpoint {
                client: Some(harness_llm::OxenClient::new(base_url, "local", &id)),
                context_window: Some(context),
                max_output_tokens: None,
                accepts_images: Some(false),
            });
        }
        Some(harness_agent::ModelEndpoint {
            // A local chat's client reaches only its own server.
            client: serving.and_then(|_| harness_runtime::connection::build_client(model).ok()),
            context_window: harness_local::limits::context_window(model),
            max_output_tokens: harness_local::limits::max_output_tokens(model),
            accepts_images: harness_local::limits::accepts_images(model),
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

/// Put the agent on `stage`: its model (a swap only when it differs), effort
/// and tier, the lineup's utility roles, and the stage on every later usage
/// row. Prints one line when the stage or the model changed.
async fn enter_stage(
    agent: &mut Agent,
    chat: &mut ChatLineup,
    stage: Stage,
    why: &str,
    ui: &Ui,
) -> Result<()> {
    chat.refresh(&files(agent));
    let target = stage_model(chat, stage);
    let moved = agent.model() != target.model;
    if moved {
        seat(agent, &target.model, ui).await?;
        crate::pricing::warm_for(agent.base_url(), &target.model).await;
    }
    agent.enter_stage(&chat.lineup.name, &target);
    agent.set_roles(roles(Some(&chat.lineup)));
    crate::endpoint::follow_fleet(agent);
    let changed = chat.stage != stage;
    chat.stage = stage;
    save(agent, chat)?;
    if moved || changed {
        let rate = crate::pricing::session_rate(agent.model())
            .and_then(|r| crate::pricing::format_rate(&r))
            .map(|r| format!(" · {r}"))
            .unwrap_or_default();
        println!(
            "  {} {} {}{}",
            ui.brown(&format!("🐂 {}:", chat.lineup.name)),
            ui.cream(&format!("{} on {}", stage.name(), agent.model())),
            ui.dim(&format!("({why})")),
            ui.dim(&rate),
        );
    }
    Ok(())
}

/// Bring a rebuilt agent back to its chat's recorded stage: the stage on its
/// spend and the lineup's roles. The model is already right (the session row
/// names it).
pub(crate) fn restore(agent: &mut Agent) {
    let Some(chat) = chat(agent) else {
        return;
    };
    agent.enter_stage(&chat.lineup.name, &stage_model(&chat, chat.stage));
    agent.set_roles(roles(Some(&chat.lineup)));
    crate::endpoint::follow_fleet(agent);
}

/// Resolve what `--lineup` or `/lineup NAME` named: a saved lineup, or a
/// one-line `plan=…,implement=…` spec.
fn resolve(agent: &Agent, given: &str) -> Result<(Lineup, bool)> {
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
        .map(|e| e.lineup.name)
        .collect();
    if known.is_empty() {
        bail!(
            "there is no lineup called `{given}`. Make one with \
             `/lineup new {given} plan=MODEL implement=MODEL review=MODEL`"
        )
    }
    bail!(
        "there is no lineup called `{given}`. Saved lineups: {}",
        known.join(", ")
    )
}

/// Put this chat on a lineup. A saved one is remembered for new chats.
async fn use_lineup(agent: &mut Agent, lineup: Lineup, saved: bool, ui: &Ui) -> Result<()> {
    lineup.check()?;
    let base_model = chat(agent)
        .map(|c| c.base_model)
        .unwrap_or_else(|| agent.model().to_string());
    let mut next = ChatLineup::new(lineup, base_model);
    let stage = if agent.plan_mode() {
        Stage::Plan
    } else {
        Stage::Implement
    };
    // Force the announcement even when the stage's model is the chat's.
    next.stage = if stage == Stage::Plan {
        Stage::Implement
    } else {
        Stage::Plan
    };
    enter_stage(agent, &mut next, stage, "lineup chosen", ui).await?;
    if saved {
        if let Err(e) = harness_runtime::models::set_selected_lineup(Some(&next.lineup.name)) {
            println!(
                "  {} {e}",
                ui.dim("couldn't remember this lineup for new chats:")
            );
        }
    }
    Ok(())
}

/// Take this chat off its lineup, back onto the model it had before.
async fn leave(agent: &mut Agent, ui: &Ui) -> Result<()> {
    let Some(current) = chat(agent) else {
        println!("  {}", ui.dim("this chat isn't on a lineup"));
        return Ok(());
    };
    if agent.model() != current.base_model {
        seat(agent, &current.base_model, ui).await?;
    }
    forget(agent)?;
    forget_default();
    println!(
        "  {} {}",
        ui.brown("🐂 lineup off:"),
        ui.cream(&format!("every stage on {}", agent.model()))
    );
    Ok(())
}

/// Drop the chat's lineup without moving its model: the user just picked a
/// single model with `/model`.
pub(crate) fn forget(agent: &mut Agent) -> Result<()> {
    if chat(agent).is_none() {
        return Ok(());
    }
    agent
        .usage_store()
        .clear_session_state(agent.session_id(), LINEUP_STATE)
        .map_err(|e| anyhow!("clearing this chat's lineup: {e}"))?;
    agent.leave_lineup(None);
    agent.set_roles(roles(None));
    crate::endpoint::follow_fleet(agent);
    Ok(())
}

/// The user went back to a single model: new chats start on one too.
/// Best-effort, like remembering a model pick.
pub(crate) fn forget_default() {
    let _ = harness_runtime::models::set_selected_lineup(None);
}

/// Apply `--lineup` at startup, or bring a resumed chat back to its stage.
/// An interactive session started with no `--model` picks up the lineup the
/// user last chose, as it picks up the last model.
pub(crate) async fn startup(
    agent: &mut Agent,
    given: Option<&str>,
    adopt_default: bool,
    ui: &Ui,
) -> Result<()> {
    if let Some(given) = given {
        let (lineup, saved) = resolve(agent, given)?;
        return use_lineup(agent, lineup, saved, ui).await;
    }
    if chat(agent).is_some() {
        restore(agent);
        return Ok(());
    }
    if adopt_default {
        if let Some(lineup) =
            harness_runtime::models::selected_lineup().and_then(|name| files(agent).find(&name))
        {
            use_lineup(agent, lineup, true, ui).await?;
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
    let turn = current.next_turn(agent.plan_mode());
    let mut stage = turn.stage;
    let mut why = match stage {
        Stage::Fix => "fixing review findings",
        Stage::Plan => "plan mode on",
        _ => "back to implementing",
    };
    if let (true, Some(prompt)) = (turn.check_for_plan, prompt) {
        agent.set_roles(roles(Some(&current.lineup)));
        if agent.plan_check(prompt).await == PlanVerdict::Plan {
            agent.enter_plan_mode()?;
            stage = Stage::Plan;
            why = "this looks worth planning first; /plan off to skip";
        }
    }
    enter_stage(agent, &mut current, stage, why, ui).await
}

/// `/plan` just changed plan mode: move the lineup with it. `approved` marks
/// the next turn as running an approved plan, so it isn't re-checked.
pub(crate) async fn after_plan_command(agent: &mut Agent, approved: bool, ui: &Ui) -> Result<()> {
    let Some(mut current) = chat(agent) else {
        return Ok(());
    };
    let (stage, why) = if agent.plan_mode() {
        (Stage::Plan, "plan mode on")
    } else if approved {
        current.plan_approved = true;
        (Stage::Implement, "plan approved")
    } else {
        (Stage::Implement, "plan mode off")
    };
    enter_stage(agent, &mut current, stage, why, ui).await
}

/// The review and verify models for this chat's lineup, when it has one.
pub(crate) fn review_models(agent: &Agent) -> Result<Option<harness_review::ReviewModels>> {
    let Some(current) = chat(agent) else {
        return Ok(None);
    };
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
                    "the {} lineup reviews on the local model {model}, which isn't the one \
                     this chat is running. In the terminal a review can use a local model only \
                     when the chat is on it; put the stage on a cloud model",
                    current.lineup.name
                )
            }
        }
    }
    Ok(Some(models))
}

/// A review came back with `findings`: the lineup moves to its fix stage for
/// the next turn.
pub(crate) async fn after_review(agent: &mut Agent, findings: usize, ui: &Ui) -> Result<()> {
    let Some(mut current) = chat(agent) else {
        return Ok(());
    };
    if findings == 0 {
        return Ok(());
    }
    current.fix_next = true;
    enter_stage(agent, &mut current, Stage::Fix, "review found problems", ui).await
}

/// A fingerprint of the workspace's uncommitted changes, for a chat whose
/// lineup may review them unasked. `None` for every other chat, so they
/// never pay for the diff.
pub(crate) fn watch_tree(agent: &Agent, unattended: bool) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let current = chat(agent)?;
    if !(current.lineup.auto || unattended) {
        return None;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    match harness_review::resolve_target(
        &workspace(agent),
        harness_review::ReviewTarget::Uncommitted,
    ) {
        Ok(input) => input.diff.hash(&mut hasher),
        // A clean tree, or no repository: one fixed value.
        Err(_) => 0u8.hash(&mut hasher),
    }
    Some(hasher.finish())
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

/// What this chat has spent so far, as far as it can be priced.
fn spent_usd(agent: &Agent) -> f64 {
    crate::spend::Ledger::for_agent(agent)
        .and_then(|ledger| ledger.spend(crate::spend::Tokens::default()).ok())
        .and_then(|spend| spend.price.usd())
        .unwrap_or(0.0)
}

fn over_cap(agent: &Agent, current: &ChatLineup, next: &str, ui: &Ui) -> bool {
    let Some(cap) = current.lineup.max_usd else {
        return false;
    };
    let spent = spent_usd(agent);
    if spent < cap {
        return false;
    }
    println!(
        "  {} {}",
        ui.red("■ stopped before"),
        ui.cream(&format!(
            "{next}: this chat has spent ${spent:.2}, and the {} lineup's cap is ${cap:.2}",
            current.lineup.name
        ))
    );
    true
}

/// The newest plan in `root` written since `since`, as a path relative to it.
fn fresh_plan(root: &Path, since: SystemTime) -> Option<String> {
    let path = harness_agent::plan_mode::resolve_plan(root, None)?;
    let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok()?;
    (modified >= since).then(|| harness_agent::plan_mode::display_plan(root, &path))
}

/// Decide what follows a finished turn.
///
/// A plan-mode turn that left a plan on disk is announced; an auto lineup
/// (or an unattended run, which has nobody to ask) approves it and runs it.
/// An implementing turn that changed the tree is followed by one review,
/// and a review that found problems by one fix turn.
pub(crate) async fn after_turn(
    agent: &mut Agent,
    started: SystemTime,
    changed_tree: bool,
    reviewed: &mut bool,
    unattended: bool,
    ui: &Ui,
) -> Result<Next> {
    let current = chat(agent);
    let auto = unattended || current.as_ref().is_some_and(|c| c.lineup.auto);
    if agent.plan_mode() {
        let root = workspace(agent);
        let Some(path) = fresh_plan(&root, started) else {
            if !unattended {
                return Ok(Next::Wait);
            }
            agent.leave_plan_mode()?;
            after_plan_command(agent, true, ui).await?;
            return Ok(Next::Turn(NO_PLAN_PROMPT.to_string()));
        };
        let Some(current) = current.filter(|_| auto) else {
            println!(
                "  {} {}",
                ui.brown("🗺 plan ready:"),
                ui.cream(&format!(
                    "{path} — /plan show to read it, /plan approve to run it"
                ))
            );
            return Ok(Next::Wait);
        };
        if over_cap(agent, &current, "running the plan", ui) {
            return Ok(Next::Wait);
        }
        let approved = agent.approve_plan(&root, Some(&path))?;
        println!(
            "  {} {}",
            ui.green("🗺 plan approved automatically:"),
            ui.cream(&approved.path)
        );
        after_plan_command(agent, true, ui).await?;
        return Ok(Next::Turn(approved.prompt));
    }
    let Some(current) = current.filter(|_| auto) else {
        return Ok(Next::Wait);
    };
    if !*reviewed
        && changed_tree
        && current.stage == Stage::Implement
        && !over_cap(agent, &current, "the review", ui)
    {
        *reviewed = true;
        return Ok(Next::Review);
    }
    Ok(Next::Wait)
}

/// The per-stage cost table printed when an unattended lineup run ends, so a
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

// --- /lineup -----------------------------------------------------------------

/// One row per stage: what it runs on and what that costs.
fn print_seats(current: &ChatLineup, ui: &Ui) {
    println!(
        "  {} {}",
        ui.brown(&format!("🐂 {}", current.lineup.name)),
        ui.dim(if current.lineup.auto {
            "· auto: runs every stage without asking"
        } else {
            "· stops for you to approve the plan and pick findings"
        })
    );
    for stage in Stage::ALL {
        let seat = current.seat(stage);
        let own = current
            .lineup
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
    if let Some(cap) = current.lineup.max_usd {
        println!("    {}", ui.dim(&format!("auto runs stop at ${cap:.2}")));
    }
}

fn print_list(agent: &Agent, ui: &Ui) {
    let entries = files(agent).list();
    if entries.is_empty() {
        println!(
            "  {}",
            ui.dim("no lineups yet — /lineup new NAME plan=MODEL implement=MODEL review=MODEL")
        );
        return;
    }
    let current = chat(agent).map(|c| c.lineup.name);
    for entry in entries {
        let mark = if current.as_deref() == Some(entry.lineup.name.as_str()) {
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
            ui.cream(&format!("{:<16}", entry.lineup.name)),
            ui.dim(&entry.lineup.summary()),
            ui.dim(&format!("{scope}{mark}")),
        );
    }
}

/// Build a lineup by picking a model for each stage. `None` when cancelled.
fn build_interactively(agent: &Agent, name: Option<&str>, ui: &Ui) -> Result<Option<Lineup>> {
    let name = match name {
        Some(name) => name.to_string(),
        None => {
            let entered = picker::card_input(
                ui,
                &picker::CardInputSpec {
                    header: "Lineup",
                    title: "Name this lineup",
                    help: &["A short name you'll pick it by, like `frugal` or `careful`.".into()],
                    prompt: "name ❯",
                    initial: "",
                    mask: false,
                    collapse_label: "🐂 lineup:",
                },
            )?
            .entered();
            match entered {
                Some(name) => name,
                None => return Ok(None),
            }
        }
    };
    let mut lineup = Lineup::blank(name);
    lineup.check()?;
    let rows = crate::commands::model::model_rows();
    for stage in Stage::ALL {
        let inherited = lineup.seat(stage, agent.model()).model;
        let keep = match stage.inherits() {
            Some(parent) => format!("same as {} ({inherited})", parent.name()),
            None => format!("the chat's model ({inherited})"),
        };
        let mut options = vec![Choice::new(keep.clone(), "no model of its own")];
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
        let Some(picked) = picker::select(ui, stage.name(), &question, &options, false)? else {
            return Ok(None);
        };
        let picked = picked.into_iter().next().unwrap_or_default();
        if !picked.trim().is_empty() && picked != keep {
            lineup.set_model(stage, Some(picked));
        }
    }
    Ok(Some(lineup))
}

const USAGE: &str = "usage: /lineup [NAME | off | list | show | new [NAME] [plan=MODEL …] \
    | stage STAGE | auto on|off | cap DOLLARS|off | rm NAME]";

/// `/lineup`: pick, build, inspect or leave a lineup.
pub(crate) async fn handle_repl(rest: Option<String>, agent: &mut Agent, ui: &Ui) -> Result<()> {
    crate::pricing::seed_from_disk();
    let rest = rest.unwrap_or_default();
    let (word, tail) = match rest.trim().split_once(char::is_whitespace) {
        Some((word, tail)) => (word, tail.trim()),
        None => (rest.trim(), ""),
    };
    match (word.to_ascii_lowercase().as_str(), tail) {
        ("", _) => pick(agent, ui).await,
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
                    ui.dim("this chat isn't on a lineup — /lineup to pick one")
                ),
            }
            Ok(())
        }
        ("new", spec) => new_lineup(agent, spec, ui).await,
        ("stage", name) => {
            let stage = Stage::parse(name).ok_or_else(|| {
                anyhow!("`{name}` isn't a stage; stages are plan, implement, review, verify, fix")
            })?;
            let mut current = chat(agent).ok_or_else(|| anyhow!("this chat isn't on a lineup"))?;
            current.fix_next = stage == Stage::Fix;
            enter_stage(agent, &mut current, stage, "stage chosen", ui).await
        }
        ("auto", flag) => {
            let on = match flag.to_ascii_lowercase().as_str() {
                "on" | "yes" | "true" => true,
                "off" | "no" | "false" => false,
                _ => bail!("{USAGE}"),
            };
            edit_current(agent, ui, |lineup| lineup.auto = on)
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
            edit_current(agent, ui, |lineup| lineup.max_usd = cap)
        }
        ("rm" | "remove" | "delete", name) if !name.is_empty() => {
            let files = files(agent);
            let removed = files.remove(Scope::Project, name)? || files.remove(Scope::User, name)?;
            if removed {
                println!("  {} {}", ui.brown("🐂 removed:"), ui.cream(name));
            } else {
                println!(
                    "  {}",
                    ui.dim(&format!("there is no lineup called `{name}`"))
                );
            }
            Ok(())
        }
        (_, _) if rest.contains('=') => {
            let (lineup, saved) = resolve(agent, rest.trim())?;
            use_lineup(agent, lineup, saved, ui).await
        }
        _ => {
            let (lineup, saved) = resolve(agent, rest.trim())?;
            use_lineup(agent, lineup, saved, ui).await
        }
    }
}

/// Change the chat's lineup in place and save it where it came from.
fn edit_current(agent: &mut Agent, ui: &Ui, change: impl FnOnce(&mut Lineup)) -> Result<()> {
    let mut current = chat(agent).ok_or_else(|| anyhow!("this chat isn't on a lineup"))?;
    change(&mut current.lineup);
    current.lineup.check()?;
    let files = files(agent);
    if let Some(entry) = files
        .list()
        .into_iter()
        .find(|e| e.lineup.name.eq_ignore_ascii_case(&current.lineup.name))
    {
        files.save(entry.scope, &current.lineup)?;
    }
    save(agent, &current)?;
    print_seats(&current, ui);
    Ok(())
}

/// `/lineup new [NAME] [plan=MODEL …] [--project]`.
async fn new_lineup(agent: &mut Agent, spec: &str, ui: &Ui) -> Result<()> {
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
    let lineup = if stages.is_empty() {
        match build_interactively(agent, name, ui)? {
            Some(lineup) => lineup,
            None => {
                println!("  {}", ui.dim("no lineup made"));
                return Ok(());
            }
        }
    } else {
        let name = name.ok_or_else(|| {
            anyhow!("give the lineup a name: /lineup new NAME plan=MODEL implement=MODEL")
        })?;
        parse_inline(name, stages)?
    };
    files(agent).save(scope, &lineup)?;
    println!(
        "  {} {} {}",
        ui.brown("🐂 saved:"),
        ui.cream(&lineup.name),
        ui.dim(&lineup.summary())
    );
    use_lineup(agent, lineup, true, ui).await
}

/// The bare `/lineup` picker: every saved lineup, "off", and "new".
async fn pick(agent: &mut Agent, ui: &Ui) -> Result<()> {
    const OFF: &str = "off";
    const NEW: &str = "new…";
    let current = chat(agent);
    let mut options: Vec<Choice> = files(agent)
        .list()
        .into_iter()
        .map(|entry| {
            let mark = if current
                .as_ref()
                .is_some_and(|c| c.lineup.name == entry.lineup.name)
            {
                " ← this chat"
            } else {
                ""
            };
            Choice::new(
                entry.lineup.name.clone(),
                format!("{}{mark}", entry.lineup.summary()),
            )
        })
        .collect();
    options.push(Choice::new(NEW, "pick a model for each stage"));
    if let Some(current) = &current {
        options.push(Choice::new(
            OFF,
            format!("back to one model ({})", current.base_model),
        ));
    }
    let question = match &current {
        Some(c) => format!(
            "On `{}`, {} stage — switch lineups?",
            c.lineup.name,
            c.stage.name()
        ),
        None => "Put this chat on a lineup: a model for each stage of the work".to_string(),
    };
    let Some(picked) = picker::select(ui, "Lineup", &question, &options, false)? else {
        // Cancelled, or no interactive terminal: report where the chat is.
        match &current {
            Some(current) => print_seats(current, ui),
            None => print_list(agent, ui),
        }
        return Ok(());
    };
    match picked.into_iter().next().unwrap_or_default().as_str() {
        "" => Ok(()),
        OFF => leave(agent, ui).await,
        NEW => new_lineup(agent, "", ui).await,
        name => {
            let (lineup, saved) = resolve(agent, name)?;
            use_lineup(agent, lineup, saved, ui).await
        }
    }
}

/// The lineup run around one headless prompt: plan (when the check says so),
/// approve, implement, review, fix. Returns the prompt to run next, or
/// `None` when the run is over. `review` runs the review pipeline.
pub(crate) struct Unattended {
    started: SystemTime,
    watch: Option<u64>,
    reviewed: bool,
}

impl Unattended {
    pub(crate) fn begin(agent: &Agent) -> Self {
        Unattended {
            started: SystemTime::now(),
            watch: watch_tree(agent, true),
            reviewed: false,
        }
    }

    /// What follows the turn that just finished.
    pub(crate) async fn next(&mut self, agent: &mut Agent, ui: &Ui) -> Result<Next> {
        let changed = self.watch.is_some() && watch_tree(agent, true) != self.watch;
        let next = after_turn(agent, self.started, changed, &mut self.reviewed, true, ui).await?;
        self.started = SystemTime::now();
        // Each turn is judged on what it changed itself: a plan file written
        // while planning is not an implementation to review.
        self.watch = watch_tree(agent, true);
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use harness_agent::AgentConfig;
    use harness_llm::OxenClient;
    use harness_store::{HistoryStore, SessionMeta};
    use harness_tools::ToolRegistry;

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

    fn on_lineup(agent: &Agent, spec: &str) -> ChatLineup {
        let chat = ChatLineup::new(
            parse_inline("unit-test-lineup-7f3", spec).unwrap(),
            "chat-model",
        );
        save(agent, &chat).unwrap();
        chat
    }

    #[test]
    fn a_name_resolves_to_a_saved_lineup_or_a_one_line_spec_or_says_what_exists() {
        let ws = tempfile::tempdir().unwrap();
        let agent = agent_in(ws.path());
        let files = Files {
            user: None,
            project: Some(
                ws.path()
                    .join(harness_runtime::lineups::PROJECT_LINEUPS_FILE),
            ),
            snapshot: false,
        };
        files
            .save(
                Scope::Project,
                &parse_inline("team", "plan=a,implement=b").unwrap(),
            )
            .unwrap();

        let (inline, saved) = resolve(&agent, "plan=x,implement=y").unwrap();
        assert_eq!((inline.name.as_str(), saved), (INLINE_NAME, false));
        let error = resolve(&agent, "nope").unwrap_err().to_string();
        assert!(error.contains("no lineup called `nope`"), "{error}");
    }

    #[tokio::test]
    async fn an_unattended_run_with_no_plan_file_leaves_plan_mode_and_carries_on() {
        let ws = tempfile::tempdir().unwrap();
        let mut agent = agent_in(ws.path());
        on_lineup(&agent, "plan=chat-model");
        let mut reviewed = false;
        // Not in plan mode, nothing changed: nothing follows.
        let next = after_turn(
            &mut agent,
            SystemTime::now(),
            false,
            &mut reviewed,
            true,
            &Ui::plain(),
        )
        .await
        .unwrap();
        assert_eq!(next, Next::Wait);
    }

    #[tokio::test]
    async fn a_changed_tree_is_reviewed_once_and_findings_are_fixed_once() {
        let ws = tempfile::tempdir().unwrap();
        let mut agent = agent_in(ws.path());
        on_lineup(&agent, "implement=chat-model,auto");
        let ui = Ui::plain();
        let mut reviewed = false;
        let started = SystemTime::now();

        let next = after_turn(&mut agent, started, true, &mut reviewed, false, &ui)
            .await
            .unwrap();
        assert_eq!(next, Next::Review);
        assert!(reviewed);

        // The review found problems: one fix turn, on the fix stage.
        assert_eq!(fix_prompt(&agent, &ui), None, "nothing to fix yet");
        after_review(&mut agent, 2, &ui).await.unwrap();
        assert_eq!(fix_prompt(&agent, &ui).as_deref(), Some(AUTO_FIX_PROMPT));
        before_turn(&mut agent, Some(AUTO_FIX_PROMPT), &ui)
            .await
            .unwrap();
        assert_eq!(agent.usage_tags().stage, "fix");
        assert_eq!(chat(&agent).unwrap().stage, Stage::Fix);

        // The fix turn changed the tree too, but nothing is reviewed again.
        let next = after_turn(&mut agent, started, true, &mut reviewed, false, &ui)
            .await
            .unwrap();
        assert_eq!(next, Next::Wait);
        // And the turn after that is back on implement.
        before_turn(&mut agent, Some("thanks"), &ui).await.unwrap();
        assert_eq!(agent.usage_tags().stage, "implement");
    }

    #[tokio::test]
    async fn a_gated_lineup_never_reviews_or_approves_by_itself() {
        let ws = tempfile::tempdir().unwrap();
        let mut agent = agent_in(ws.path());
        on_lineup(&agent, "implement=chat-model");
        let mut reviewed = false;
        let next = after_turn(
            &mut agent,
            SystemTime::now(),
            true,
            &mut reviewed,
            false,
            &Ui::plain(),
        )
        .await
        .unwrap();
        assert_eq!(next, Next::Wait);
        assert!(watch_tree(&agent, false).is_none(), "no diff is taken");
    }

    #[tokio::test]
    async fn picking_one_model_leaves_the_lineup_and_untags_the_spend() {
        let ws = tempfile::tempdir().unwrap();
        let mut agent = agent_in(ws.path());
        on_lineup(&agent, "implement=chat-model");
        restore(&mut agent);
        assert_eq!(agent.usage_tags().lineup, "unit-test-lineup-7f3");
        forget(&mut agent).unwrap();
        assert!(chat(&agent).is_none());
        assert_eq!(agent.usage_tags(), &harness_agent::UsageTags::default());
    }
}
