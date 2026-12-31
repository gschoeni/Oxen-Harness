//! Combos on the host: putting a chat on a named set of stage models and
//! moving it from stage to stage.
//!
//! The file format and the rule for which model a stage runs on belong to
//! [`harness_runtime::combos`]. This module does what only a host can: swap
//! the chat's client and model, keep its session row and fleet spawner in
//! step, and tell clients what changed.
//!
//! A chat's combo lives in its `session_state`, so a chat that is rebuilt
//! (its agent evicted while idle, the app restarted) comes back at the stage
//! it left. The session row always names the model the chat is on *now*,
//! which is what lets every existing path (cold resume, dormant local
//! models, the unreachable-model notice) keep working unchanged.

use std::path::Path;

use harness_agent::{Agent, ModelRoles, PlanVerdict, StageModel};
use harness_protocol::{ComboInfo, ComboSeat, ProtocolEvent, SessionInfo};
use harness_runtime::combos::{
    follow_up, ChatCombo, Combo, Entry, Files, Follow, Scope, Stage, TurnEnd, AUTO_FIX_PROMPT,
};
use harness_store::{COMBO_STATE, MODE_CLOUD, MODE_LOCAL, PLAN_MODE_STATE};

use crate::service::{installed_local_id, lock_between_turns, SessionService};

/// What to put a chat on.
#[derive(Debug, Clone)]
pub enum ComboChoice {
    /// A saved combo, by name.
    Saved(String),
    /// A combo that isn't saved anywhere (`--combo plan=…`).
    Inline(Combo),
    /// No combo: back to the single model the chat had before.
    Off,
}

/// What a combo wants to happen once a turn has finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AfterTurn {
    /// Nothing: wait for the user.
    Wait,
    /// Run this prompt as the next turn (an auto-approved plan).
    Turn(String),
    /// Review what the turn changed.
    Review,
}

/// The prompt of an auto combo's fix turn.
pub(crate) const FIX_PROMPT: &str = AUTO_FIX_PROMPT;

/// The stage as an agent runs it.
fn stage_model(chat: &ChatCombo, stage: Stage) -> StageModel {
    let seat = chat.seat(stage);
    StageModel {
        stage: stage.name().to_string(),
        model: seat.model,
        effort: seat.effort,
        tier: seat.tier,
    }
}

/// A chat's combo as clients show it.
pub(crate) fn combo_info(chat: &ChatCombo) -> ComboInfo {
    ComboInfo {
        name: chat.combo.name.clone(),
        stage: chat.stage.name().to_string(),
        auto: chat.combo.auto,
        saved: chat.saved,
        seats: Stage::ALL
            .into_iter()
            .filter(|stage| chat.combo.steps.includes(*stage))
            .map(|stage| {
                let seat = chat.seat(stage);
                ComboSeat {
                    stage: stage.name().to_string(),
                    model: seat.model,
                    effort: seat.effort,
                    tier: seat.tier,
                    own: chat
                        .combo
                        .spec(stage)
                        .is_some_and(|spec| spec.model.is_some()),
                }
            })
            .collect(),
    }
}

impl SessionService {
    /// The combo files for `session`'s workspace.
    pub fn combo_files(&self, session: &str) -> Files {
        Files::for_workspace(Some(&self.session_workspace(session)))
    }

    /// Every combo `session` can pick: the user's, then its project's.
    /// Fails, naming the file, when one of them can't be parsed: a picker
    /// that quietly listed nothing would look like the combos were gone.
    pub fn combos(&self, session: &str) -> Result<Vec<Entry>, String> {
        let files = self.combo_files(session);
        let problems = files.problems();
        if problems.is_empty() {
            Ok(files.list())
        } else {
            Err(problems.join("; "))
        }
    }

    /// Save a combo and return the refreshed list.
    pub fn save_combo(
        &self,
        session: &str,
        scope: Scope,
        combo: &Combo,
    ) -> Result<Vec<Entry>, String> {
        let files = self.combo_files(session);
        files.save(scope, combo).map_err(|e| e.to_string())?;
        Ok(files.list())
    }

    /// Apply a quick edit between turns, keeping the current stage and any
    /// pending handoff when that stage still belongs to the combo.
    pub async fn update_session_combo(
        &self,
        session: &str,
        scope: Scope,
        previous: &Combo,
        next: &Combo,
    ) -> Result<(Vec<Entry>, SessionInfo), String> {
        let arc = self.agent_or_build(session).await?;
        let mut agent = lock_between_turns(&arc)?;
        self.restore_combo(session, &mut agent)?;
        let mut chat = self
            .chat_combo(session)?
            .filter(|chat| chat.saved && chat.combo.name == previous.name)
            .ok_or("The active combo changed. Reopen combo options.")?;
        if agent.plan_mode() && !next.steps.includes(Stage::Plan) {
            return Err("Exit plan mode to turn off Plan.".into());
        }
        let files = self.combo_files(session);
        files
            .replace(scope, previous, next)
            .map_err(|e| e.to_string())?;
        chat.combo = next.clone();
        let stage = if chat.fix_next && next.steps.includes(Stage::Fix) && !agent.plan_mode() {
            Stage::Fix
        } else {
            chat.fix_next = false;
            next.steps.starting_stage(agent.plan_mode())
        };
        if let Err(e) = self
            .enter_stage(&mut agent, &mut chat, stage, "combo edited")
            .await
        {
            files.replace(scope, next, previous).map_err(|rollback| {
                format!("{e}. Could not restore the previous combo: {rollback}")
            })?;
            return Err(e);
        }
        if next.name != previous.name
            && harness_runtime::models::selected_combo().as_ref() == Some(&previous.name)
        {
            self.remember_combo(session, Some(&next.name));
        }
        Ok((files.list(), self.info_for(&agent)))
    }

    /// Delete a combo and return the refreshed list. Chats already running
    /// it keep their own copy.
    pub fn delete_combo(
        &self,
        session: &str,
        scope: Scope,
        name: &str,
    ) -> Result<Vec<Entry>, String> {
        let files = self.combo_files(session);
        files.remove(scope, name).map_err(|e| e.to_string())?;
        Ok(files.list())
    }

    /// The combo `session` runs, if any.
    pub fn chat_combo(&self, session: &str) -> Result<Option<ChatCombo>, String> {
        self.store()?
            .session_state(session, COMBO_STATE)
            .map_err(|e| format!("reading the combo of session {session}: {e}"))
    }

    fn save_chat_combo(&self, session: &str, chat: &ChatCombo) -> Result<(), String> {
        self.store()?
            .save_session_state(session, COMBO_STATE, chat)
            .map_err(|e| format!("recording the combo of session {session}: {e}"))
    }

    /// Whether `session` is held in plan mode, as recorded: the truth for a
    /// chat whose agent isn't in memory.
    pub(crate) fn recorded_plan_mode(&self, session: &str) -> Result<bool, String> {
        self.store()?
            .session_state::<bool>(session, PLAN_MODE_STATE)
            .map(|on| on.unwrap_or(false))
            .map_err(|e| format!("reading plan mode for session {session}: {e}"))
    }

    fn record_plan_mode(&self, session: &str, on: bool) -> Result<(), String> {
        let store = self.store()?;
        if on {
            store.save_session_state(session, PLAN_MODE_STATE, &true)
        } else {
            store.clear_session_state(session, PLAN_MODE_STATE)
        }
        .map_err(|e| format!("recording plan mode for session {session}: {e}"))?;
        self.sink.emit(ProtocolEvent::PlanMode {
            session: session.to_string(),
            on,
        });
        Ok(())
    }

    /// The utility roles for a chat on `combo`: its own where it names
    /// them, `limits.json`'s otherwise.
    fn roles_for(&self, combo: Option<&Combo>) -> ModelRoles {
        let limits = harness_runtime::limits::load();
        let utility = combo.map(|l| l.utility.clone()).unwrap_or_default();
        ModelRoles {
            smol: utility.smol.or(limits.smol_model),
            summary: utility.summary.or(limits.summary_model),
            study: limits.study_model,
        }
    }

    /// Put `session` on a combo, or take it off one. The chat keeps its
    /// conversation; a combo starts at the implement stage (the plan stage
    /// when the chat is in plan mode). As the user's latest pick, a saved
    /// combo is also what new chats start on.
    pub async fn set_session_combo(
        &self,
        session: &str,
        choice: ComboChoice,
    ) -> Result<SessionInfo, String> {
        let arc = self.agent_or_build(session).await?;
        let mut agent = lock_between_turns(&arc)?;
        self.restore_combo(session, &mut agent)?;
        let current = self.chat_combo(session)?;
        let (combo, saved) = match choice {
            ComboChoice::Off => {
                self.leave_combo(&mut agent, current).await?;
                self.remember_combo(session, None);
                return Ok(self.info_for(&agent));
            }
            ComboChoice::Saved(name) => {
                let combo = self
                    .combo_files(session)
                    .find(&name)
                    .ok_or_else(|| format!("there is no combo called `{}`", name.trim()))?;
                (combo, true)
            }
            ComboChoice::Inline(combo) => {
                combo.check().map_err(|e| e.to_string())?;
                (combo, false)
            }
        };
        // Switching combos keeps the model the chat had before any combo.
        let base_model = current
            .map(|chat| chat.base_model)
            .unwrap_or_else(|| agent.model().to_string());
        let mut chat = ChatCombo::new(combo, base_model, saved);
        let stage = chat.combo.steps.starting_stage(agent.plan_mode());
        self.enter_stage(&mut agent, &mut chat, stage, "combo chosen")
            .await?;
        if saved {
            self.remember_combo(session, Some(&chat.combo.name));
        }
        Ok(self.info_for(&agent))
    }

    /// Take a chat off its combo: back onto the model it had before, with
    /// no stage on its spend.
    async fn leave_combo(&self, agent: &mut Agent, chat: Option<ChatCombo>) -> Result<(), String> {
        let Some(chat) = chat else {
            return Ok(());
        };
        if agent.model() != chat.base_model {
            self.seat_agent(agent, &chat.base_model).await?;
        }
        self.forget_combo(agent)
    }

    /// Drop the chat's combo without moving its model: the caller is about
    /// to put the chat on a model of the user's choosing.
    pub(crate) fn forget_combo(&self, agent: &mut Agent) -> Result<(), String> {
        let session = agent.session_id().to_string();
        if self.chat_combo(&session)?.is_none() {
            return Ok(());
        }
        self.store()?
            .clear_session_state(&session, COMBO_STATE)
            .map_err(|e| format!("clearing the combo of session {session}: {e}"))?;
        agent.leave_combo();
        agent.set_roles(self.roles_for(None));
        if let Some(spawner) = self.fleet_spawner_for(&session) {
            spawner.follow(agent);
        }
        self.remember_combo(&session, None);
        Ok(())
    }

    /// Remember the user's latest pick for new chats. A failed write keeps
    /// the pick for this chat and says so, as a model pick does.
    pub(crate) fn remember_combo(&self, session: &str, name: Option<&str>) {
        if self.external.is_some() {
            return;
        }
        if let Err(e) = harness_runtime::models::set_selected_combo(name) {
            self.sink.emit(ProtocolEvent::Notice {
                session: session.to_string(),
                kind: "default_combo_unsaved".into(),
                text: format!("Saving your combo choice for new chats failed: {e}"),
            });
        }
    }

    /// Move a chat to `stage` by hand. Plan is plan mode (the tree locks),
    /// implement leaves it, and fix puts the next turn on the fix model.
    /// Review and verify are not places a chat can sit: they run in fresh
    /// contexts when a review is asked for, so picking one is refused with
    /// how to get there.
    pub async fn set_session_stage(
        &self,
        session: &str,
        stage: &str,
    ) -> Result<SessionInfo, String> {
        let stage = Stage::parse(stage).ok_or_else(|| {
            format!("`{stage}` isn't a stage; stages are plan, implement, review, verify, fix")
        })?;
        match stage {
            Stage::Plan => return self.set_plan_mode(session, true).await,
            Stage::Review | Stage::Verify => {
                return Err(format!(
                    "the {} stage runs when you ask for a code review (/code-review); a chat \
                     can be moved to plan, implement or fix",
                    stage.name()
                ))
            }
            Stage::Implement | Stage::Fix => {}
        }
        let arc = self.agent_or_build(session).await?;
        let mut agent = lock_between_turns(&arc)?;
        self.restore_combo(session, &mut agent)?;
        let mut chat = self
            .chat_combo(session)?
            .ok_or_else(|| "this chat has no combo; pick one first".to_string())?;
        if !chat.combo.steps.includes(stage) {
            return Err(format!("Enable {} in this combo first.", stage.name()));
        }
        if agent.plan_mode() {
            agent.leave_plan_mode().map_err(|e| e.to_string())?;
            self.record_plan_mode(session, false)?;
        }
        chat.fix_next = stage == Stage::Fix;
        self.enter_stage(&mut agent, &mut chat, stage, "stage chosen")
            .await?;
        Ok(self.info_for(&agent))
    }

    /// Turn plan mode on or off for a chat. On, the tree is read-only and
    /// the chat's combo (if it has one) moves to its plan stage; off, it
    /// returns to implement without approving anything.
    pub async fn set_plan_mode(&self, session: &str, on: bool) -> Result<SessionInfo, String> {
        let arc = self.agent_or_build(session).await?;
        let mut agent = lock_between_turns(&arc)?;
        self.restore_combo(session, &mut agent)?;
        if on
            && self
                .chat_combo(session)?
                .is_some_and(|c| !c.combo.steps.includes(Stage::Plan))
        {
            return Err("Enable Plan in this combo first.".into());
        }
        if on {
            agent.enter_plan_mode()
        } else {
            agent.leave_plan_mode()
        }
        .map_err(|e| e.to_string())?;
        self.record_plan_mode(session, on)?;
        if let Some(mut chat) = self.chat_combo(session)? {
            let (stage, reason) = if on {
                (Stage::Plan, "plan mode on")
            } else {
                (chat.combo.steps.starting_stage(false), "plan mode off")
            };
            self.enter_stage(&mut agent, &mut chat, stage, reason)
                .await?;
        }
        Ok(self.info_for(&agent))
    }

    /// Recover only a plan written by this chat's last turn. The newest file
    /// in a shared workspace might belong to an unrelated conversation.
    pub async fn pending_plan(
        &self,
        session: &str,
    ) -> Result<Option<harness_protocol::PendingPlan>, String> {
        if !self.recorded_plan_mode(session)? {
            return Ok(None);
        }
        let arc = self.agent_or_build(session).await?;
        let Ok(agent) = arc.try_lock() else {
            // A running turn will announce its own plan when it finishes.
            return Ok(None);
        };
        let meta = self
            .store()?
            .session_meta(session)
            .map_err(|e| format!("reading workspace for session {session}: {e}"))?;
        let root = Path::new(&meta.workspace);
        let Some(path) = agent.plan_written_this_turn(root) else {
            return Ok(None);
        };
        let text = harness_agent::plan_mode::read_plan(&path).map_err(|e| e.to_string())?;
        Ok(Some(harness_protocol::PendingPlan {
            path: harness_agent::plan_mode::display_plan(root, &path),
            text,
        }))
    }

    /// Approve a chat's plan (the newest on disk, or the one at `path`):
    /// unlock the tree, move the chat's combo to implement, and return the
    /// prompt that runs the plan. The caller sends it as the next turn.
    ///
    /// `path` comes from a client, so it must name a file in the chat's
    /// plans directory: approval returns the file's text. `shown` is the
    /// plan text the user was looking at when they approved; if the file no
    /// longer says that, nothing is approved and the plan is offered again
    /// as it reads now.
    pub async fn approve_plan(
        &self,
        session: &str,
        path: Option<&str>,
        shown: Option<&str>,
    ) -> Result<harness_protocol::ApprovedPlan, String> {
        let arc = self.agent_or_build(session).await?;
        let mut agent = lock_between_turns(&arc)?;
        self.restore_combo(session, &mut agent)?;
        let root = self.session_workspace(session);
        let plan = match path {
            Some(path) => harness_agent::plan_mode::confined_plan(&root, path),
            None => harness_agent::plan_mode::resolve_plan(&root, None)
                .ok_or(harness_agent::plan_mode::PlanModeError::NoPlan),
        }
        .map_err(|e| e.to_string())?;
        if let Some(shown) = shown {
            let text = harness_agent::plan_mode::read_plan(&plan).map_err(|e| e.to_string())?;
            if text != shown {
                let path = harness_agent::plan_mode::display_plan(&root, &plan);
                self.sink.emit(ProtocolEvent::PlanReady {
                    session: session.to_string(),
                    path: path.clone(),
                    text,
                });
                return Err(harness_agent::plan_mode::PlanModeError::Changed { path }.to_string());
            }
        }
        let approved = self
            .approve_plan_on(&mut agent, &plan, "plan approved")
            .await?;
        Ok(harness_protocol::ApprovedPlan {
            path: approved.path,
            prompt: approved.prompt,
        })
    }

    /// Approve the plan file at `plan`, already checked to be this chat's.
    async fn approve_plan_on(
        &self,
        agent: &mut Agent,
        plan: &Path,
        reason: &str,
    ) -> Result<harness_agent::plan_mode::ApprovedPlan, String> {
        let session = agent.session_id().to_string();
        let root = self.session_workspace(&session);
        if self
            .chat_combo(&session)?
            .is_some_and(|c| !c.combo.steps.includes(Stage::Implement))
        {
            return Err("Enable Implement in this combo to run the plan.".into());
        }
        let approved = agent
            .approve_plan(&root, plan.to_str())
            .map_err(|e| e.to_string())?;
        self.record_plan_mode(&session, false)?;
        if let Some(mut chat) = self.chat_combo(&session)? {
            chat.plan_approved = true;
            self.enter_stage(agent, &mut chat, Stage::Implement, reason)
                .await?;
        }
        Ok(approved)
    }

    /// Move a chat's agent onto `model`, cloud or local, recording the move
    /// on its session row (see `SessionService::move_agent`).
    async fn seat_agent(&self, agent: &mut Agent, model: &str) -> Result<(), String> {
        match installed_local_id(model) {
            Ok(_) => {
                let (client, id, context) = self.local_client(model).await?;
                self.move_agent(agent, client, &id, MODE_LOCAL, context)
            }
            // A local model that isn't downloaded must say so, not be sent
            // to the hub under a name it has never heard of.
            Err(e) if harness_local::catalog::find(model).is_some() => Err(e),
            Err(_) => {
                let client = (self.client_factory)(model)?;
                let context = harness_local::limits::context_window(model);
                self.move_agent(agent, client, model, MODE_CLOUD, context)
            }
        }
    }

    /// Put `agent` on `stage` of `chat`'s combo: the stage's model (a swap
    /// only when it differs), its effort and tier, the combo's utility
    /// roles, and the stage on every later usage row. Records the stage and
    /// tells clients when anything changed.
    pub(crate) async fn enter_stage(
        &self,
        agent: &mut Agent,
        chat: &mut ChatCombo,
        stage: Stage,
        reason: &str,
    ) -> Result<(), String> {
        let session = agent.session_id().to_string();
        let target = stage_model(chat, stage);
        let moved = agent.model() != target.model;
        if moved {
            self.seat_agent(agent, &target.model).await?;
        }
        agent.enter_stage(&chat.combo.name, &target);
        agent.set_roles(self.roles_for(Some(&chat.combo)));
        if let Some(spawner) = self.fleet_spawner_for(&session) {
            spawner.follow(agent);
        }
        let changed = chat.stage != stage;
        chat.stage = stage;
        self.save_chat_combo(&session, chat)?;
        if moved || changed || reason == "combo chosen" {
            self.sink.emit(ProtocolEvent::StageChanged {
                session,
                combo: chat.combo.name.clone(),
                stage: stage.name().to_string(),
                model: agent.model().to_string(),
                reason: reason.to_string(),
            });
        }
        Ok(())
    }

    /// Bring a rebuilt agent back to what its chat recorded: the plan-mode
    /// latch, and its combo's stage on its spend. The model is already
    /// right, since the session row names it.
    ///
    /// Run it before reading `agent.plan_mode()`: an agent built for a chat
    /// that was only opened has no latch yet, and a command that took it at
    /// its word would leave the recorded lock to come back at the next turn.
    pub(crate) fn restore_combo(&self, session: &str, agent: &mut Agent) -> Result<(), String> {
        // A read that fails must not unlock a tree the chat left locked.
        if self.recorded_plan_mode(session)? && !agent.plan_mode() {
            if let Some(gate) = agent.permission_gate() {
                gate.set_plan_mode(true);
            }
        }
        let Some(chat) = self.chat_combo(session)? else {
            return Ok(());
        };
        let tags = agent.usage_tags();
        if tags.combo == chat.combo.name && tags.stage == chat.stage.name() {
            return Ok(());
        }
        agent.enter_stage(&chat.combo.name, &stage_model(&chat, chat.stage));
        agent.set_roles(self.roles_for(Some(&chat.combo)));
        if let Some(spawner) = self.fleet_spawner_for(session) {
            spawner.follow(agent);
        }
        Ok(())
    }

    /// Start a new chat on the combo the user last picked, if they last
    /// picked one and it still exists. A combo that fails to apply leaves
    /// the chat on its single model and says why.
    pub(crate) async fn adopt_default_combo(&self, agent: &mut Agent) {
        let Some(name) = harness_runtime::models::selected_combo() else {
            return;
        };
        let session = agent.session_id().to_string();
        let Some(combo) = self.combo_files(&session).find(&name) else {
            return;
        };
        let mut chat = ChatCombo::new(combo, agent.model().to_string(), true);
        let stage = chat.stage;
        if let Err(e) = self
            .enter_stage(agent, &mut chat, stage, "combo chosen")
            .await
        {
            self.sink.emit(ProtocolEvent::Notice {
                session,
                kind: "combo_unavailable".into(),
                text: format!("Couldn't start this chat on the {name} combo: {e}"),
            });
        }
    }

    /// Settle the stage for the turn about to run. `prompt` is the user's
    /// new message, when the turn has one: it is what the plan check reads.
    pub(crate) async fn stage_for_turn(
        &self,
        agent: &mut Agent,
        prompt: Option<&str>,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<(), String> {
        let session = agent.session_id().to_string();
        let Some(mut chat) = self.chat_combo(&session)? else {
            return Ok(());
        };
        chat.refresh(&self.combo_files(&session));
        let was_planning = agent.plan_mode();
        let turn = chat.next_turn(was_planning);
        if turn.stage == Stage::Plan && !chat.combo.steps.includes(Stage::Plan) {
            return Err(
                "Plan is off but this chat is read-only. Leave plan mode to unlock it.".into(),
            );
        }
        if turn.stage == Stage::Review {
            return Err("Review only. Use /code-review to inspect the diff.".into());
        }
        if turn.stage == Stage::Plan && !agent.plan_mode() {
            agent.enter_plan_mode().map_err(|e| e.to_string())?;
            self.record_plan_mode(&session, true)?;
        }
        let mut stage = turn.stage;
        let mut reason = match stage {
            Stage::Fix => "fixing review findings",
            Stage::Plan => "plan mode on",
            _ => "back to implementing",
        };
        if let (true, Some(prompt)) = (turn.check_for_plan, prompt) {
            // The check runs on the combo's utility model.
            agent.set_roles(self.roles_for(Some(&chat.combo)));
            if agent.plan_check(prompt, cancel).await == PlanVerdict::Plan {
                agent.enter_plan_mode().map_err(|e| e.to_string())?;
                self.record_plan_mode(&session, true)?;
                stage = Stage::Plan;
                reason = "this looks worth planning first";
            }
        }
        let entered = self.enter_stage(agent, &mut chat, stage, reason).await;
        if entered.is_err() && stage == Stage::Plan && !was_planning {
            // Roll back only a lock acquired for this failed handoff.
            if let Some(gate) = agent.permission_gate() {
                gate.set_plan_mode(false);
            }
            self.record_plan_mode(&session, false)?;
        }
        entered
    }

    /// The review and verify models for a chat's combo, when it has one.
    /// Loads a local review model's server first, since the reviewers reach
    /// it through the endpoint directory, which starts nothing.
    pub(crate) async fn review_models(
        &self,
        session: &str,
    ) -> Result<Option<harness_review::ReviewModels>, String> {
        let Some(chat) = self.chat_combo(session)? else {
            return Ok(None);
        };
        if !chat.combo.steps.includes(Stage::Review) {
            return Err("Review is off. Enable Review in this combo first.".into());
        }
        let models = harness_review::ReviewModels {
            review: stage_model(&chat, Stage::Review),
            verify: stage_model(&chat, Stage::Verify),
        };
        let mut local: Vec<&str> = Vec::new();
        for model in [models.review.model.as_str(), models.verify.model.as_str()] {
            if installed_local_id(model).is_ok() && !local.contains(&model) {
                local.push(model);
            }
        }
        match local.as_slice() {
            [] => {}
            [model] => {
                self.ensure_local_server(model).await?;
            }
            _ => {
                return Err(format!(
                    "the {} combo reviews on {} and verifies on {}, and only one local model \
                     can be loaded at a time; put one of the two stages on a cloud model",
                    chat.combo.name, models.review.model, models.verify.model
                ))
            }
        }
        Ok(Some(models))
    }

    /// A review of `session` came back with `findings`: its combo moves to
    /// the fix stage for the next turn.
    pub(crate) async fn after_review(
        &self,
        agent: &mut Agent,
        findings: usize,
    ) -> Result<(), String> {
        let session = agent.session_id().to_string();
        let Some(mut chat) = self.chat_combo(&session)? else {
            return Ok(());
        };
        if findings == 0 || !chat.combo.steps.includes(Stage::Fix) {
            return Ok(());
        }
        // `enter_stage` records the stage; only the one-turn flag is set
        // here, so the move is still announced as a change.
        chat.fix_next = true;
        let problems = if findings == 1 { "problem" } else { "problems" };
        let reason = format!("review found {findings} {problems}");
        self.enter_stage(agent, &mut chat, Stage::Fix, &reason)
            .await
    }

    /// What a chat has spent so far on model calls, subagents included.
    fn spent(&self, session: &str) -> Result<harness_store::spend::Price, String> {
        let rows = self
            .store()?
            .usage_for_tree_by_model(session)
            .map_err(|e| format!("reading what session {session} has spent: {e}"))?;
        Ok(harness_store::spend::price_rows(&rows, true, harness_local::rates::lookup).price)
    }

    /// Whether an auto run must stop before `next` because of its combo's
    /// dollar cap, saying why in the chat. Only a complete figure under the
    /// cap lets the run go on (see `Price::under_cap`): spend that can't be
    /// read, that is only a floor, or that is missing a row this process
    /// failed to record stops it.
    fn over_cap(&self, session: &str, chat: &ChatCombo, next: &str) -> bool {
        let Some(cap) = chat.combo.max_usd else {
            return false;
        };
        let lost = self
            .store()
            .is_ok_and(|store| store.usage_write_failures() > 0);
        let why = match self.spent(session) {
            Ok(price) => {
                let price = if lost { price.as_floor() } else { price };
                match price.under_cap(cap) {
                    Ok(()) => return false,
                    Err(stop) => stop.explain(cap),
                }
            }
            Err(e) => format!("the cap is ${cap:.2} and {e}"),
        };
        self.sink.emit(ProtocolEvent::Notice {
            session: session.to_string(),
            kind: "combo_cap".into(),
            text: format!(
                "Stopped before {next} ({} combo): {why}. Continue by hand, or change the \
                 combo's max_usd.",
                chat.combo.name
            ),
        });
        true
    }

    /// Decide what follows a turn that just ended (the rule itself is
    /// [`follow_up`]; this is the host acting on it).
    ///
    /// A plan-mode turn that left a plan on disk announces it (`plan.ready`)
    /// so a client can offer to approve it; an auto combo approves it and
    /// runs it. An auto combo's implementing turn that changed the tree is
    /// followed by a review, once per user message (`reviewed`). A turn that
    /// was `cut_short` is followed by nothing.
    pub(crate) async fn after_turn(
        &self,
        session: &str,
        changed_tree: bool,
        reviewed: bool,
        cut_short: bool,
    ) -> AfterTurn {
        // A background chat's idle agent may have been dropped the moment
        // its turn ended; rebuild it rather than letting an auto run stop
        // there. A rebuilt agent has no plan-mode latch until it is
        // restored from what the chat recorded.
        let Ok(arc) = self.agent_or_build(session).await else {
            return AfterTurn::Wait;
        };
        // Held by a turn the user has already started: that turn decides.
        let Ok(mut agent) = arc.try_lock() else {
            return AfterTurn::Wait;
        };
        if self.restore_combo(session, &mut agent).is_err() {
            return AfterTurn::Wait;
        }
        let chat = self.chat_combo(session).ok().flatten();
        let root = self.session_workspace(session);
        // The plan this turn's own tool calls wrote: never another chat's,
        // however recently that one was saved in the same workspace.
        let plan = agent
            .plan_mode()
            .then(|| agent.plan_written_this_turn(&root))
            .flatten()
            .and_then(|path| {
                let text = harness_agent::plan_mode::read_plan(&path).ok()?;
                Some((path, text))
            });
        let follow = follow_up(
            chat.as_ref(),
            TurnEnd {
                cut_short,
                plan_mode: agent.plan_mode(),
                wrote_plan: plan.is_some(),
                changed_tree,
                reviewed,
                unattended: false,
            },
        );
        let notice = |kind: &str, text: String| {
            self.sink.emit(ProtocolEvent::Notice {
                session: session.to_string(),
                kind: kind.into(),
                text,
            });
        };
        match (follow, chat, plan) {
            (Follow::PlanReady { approve }, chat, Some((path, text))) => {
                self.sink.emit(ProtocolEvent::PlanReady {
                    session: session.to_string(),
                    path: harness_agent::plan_mode::display_plan(&root, &path),
                    text,
                });
                let Some(chat) = chat.filter(|_| approve) else {
                    return AfterTurn::Wait;
                };
                if self.over_cap(session, &chat, "running the plan") {
                    return AfterTurn::Wait;
                }
                match self
                    .approve_plan_on(&mut agent, &path, "plan approved automatically")
                    .await
                {
                    Ok(approved) => AfterTurn::Turn(approved.prompt),
                    Err(e) => {
                        notice(
                            "plan_not_approved",
                            format!("Couldn't start the plan automatically: {e}"),
                        );
                        AfterTurn::Wait
                    }
                }
            }
            (Follow::PlanMissing, _, _) => {
                notice(
                    "plan_missing",
                    "This turn was meant to write a plan and didn't, so there is nothing to \
                     approve. The tree is still read-only: ask for the plan again, or turn plan \
                     mode off."
                        .to_string(),
                );
                AfterTurn::Wait
            }
            (Follow::Review, Some(chat), _) if !self.over_cap(session, &chat, "the review") => {
                AfterTurn::Review
            }
            _ => AfterTurn::Wait,
        }
    }

    /// Spend from the usage ledger, grouped `by` (`stage`, `model`, `combo`,
    /// `session`, `day`, `kind`): one chat and its subagents when `session`
    /// is given, everything on record otherwise. Calls with a frozen cost
    /// need no catalog; the rest are priced from the rates on hand.
    pub fn usage_report(
        &self,
        session: Option<&str>,
        by: &str,
    ) -> Result<harness_protocol::UsageReport, String> {
        let group = harness_store::UsageGroup::parse(by).ok_or_else(|| {
            let names: Vec<&str> = harness_store::UsageGroup::ALL
                .iter()
                .map(|g| g.name())
                .collect();
            format!("can't group by `{by}`; choose one of: {}", names.join(", "))
        })?;
        let store = self.store()?;
        let filter = harness_store::UsageFilter {
            tree: session,
            ..Default::default()
        };
        let slices = store
            .usage_report(&filter, group)
            .map_err(|e| format!("reading the usage ledger: {e}"))?;
        let report =
            harness_store::spend::price_report(&slices, true, harness_local::rates::lookup);
        // A row this process failed to write is spend no figure can see.
        let lost = store.usage_write_failures() > 0;
        let row = |key: &str, models: &[String], spend: &harness_store::spend::Spend| {
            harness_protocol::UsageReportRow {
                key: key.to_string(),
                models: models.to_vec(),
                calls: spend.calls,
                prompt_tokens: spend.prompt_tokens,
                cached_prompt_tokens: spend.cached_prompt_tokens,
                completion_tokens: spend.completion_tokens,
                usd: spend.price.usd(),
                complete: spend.price.is_complete() && !lost,
                unpriced_models: spend.price.unpriced().to_vec(),
            }
        };
        Ok(harness_protocol::UsageReport {
            by: group.name().to_string(),
            rows: report
                .lines
                .iter()
                .map(|line| row(&line.key, &line.models, &line.spend))
                .collect(),
            total: row("", &[], &report.total),
        })
    }

    /// Whether an auto run should make its fix turn after a review: only
    /// when the chat really is on its fix stage (the move there can fail,
    /// and a fix on the wrong model is not the run that was asked for) and
    /// the combo's cap allows the spend.
    pub(crate) fn may_fix(&self, session: &str) -> bool {
        match self.chat_combo(session) {
            Ok(Some(chat)) => {
                chat.stage == Stage::Fix
                    && chat.fix_next
                    && !self.over_cap(session, &chat, "fixing the findings")
            }
            _ => false,
        }
    }
}
