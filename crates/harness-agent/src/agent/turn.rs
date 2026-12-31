//! The turn loop: drive the model/tool cycle from a user message to a final
//! reply.
//!
//! One turn is a sequence of model calls. Each call may request tool calls;
//! the loop runs them, appends the results, and calls the model again until it
//! answers in prose. Along the way the loop budgets the context window
//! (compacting when it would overflow), retries transient model failures with
//! backoff, and emits [`AgentEvent`]s so a host can render progress live.

use std::time::Duration;

use harness_llm::stream::AssembledMessage;
use harness_llm::types::ChatMessage;
use harness_llm::{Attachment, LlmError, ToolContinuation};
use harness_tools::Concurrency;
use tokio_util::sync::CancellationToken;

use crate::error::AgentError;
use crate::event::AgentEvent;
use crate::{budget, cache, prompt};

use super::call::error_kind;
use super::{build_user_message, Agent};

/// One corrected generation for a blank response. A large write that hit
/// the output cap may need a second correction to fit.
const MAX_EMPTY_RESAMPLES: u32 = 1;
const MAX_CAP_RESAMPLES: u32 = 2;

/// The share of its allowance a lane may have left before it is told to
/// wrap up: enough for a step and a report, not for more reading.
const ALLOWANCE_WARN_PERCENT_LEFT: u64 = 20;

/// When the provider refuses a prompt as over its context window, the retry
/// compacts to this percentage of what was refused: the window is smaller
/// than the estimate assumed, by an unknown amount, so aim well under it.
const OVERFLOW_RETRY_PERCENT: usize = 70;

/// A corrective from an earlier turn must not suppress itself now, and
/// an older incomplete plan must not hijack an unrelated follow-up.
#[derive(Default)]
struct TurnState {
    /// A one-shot corrective appended to the *next* request only. Never
    /// persisted, so it stays out of the stored transcript and the chat.
    nudge: Option<ChatMessage>,
    /// Why the pending nudge was armed, surfaced to the UI when it is sent
    /// so a re-called round is never silent.
    nudge_reason: Option<String>,
    /// Whether the "announced an action but didn't call a tool" corrective has
    /// already fired this turn.
    intent_nudged: bool,
    /// Whether the "your plan still has open items" corrective has fired.
    plan_nudged: bool,
    verification: Verification,
    /// Whether a plan updated *this turn* still has unfinished items.
    plan_open: bool,
    /// Consecutive rounds that produced neither prose nor a tool call.
    empty_rounds: u32,
    /// Identical (tool, arguments, result) repeats — one nudge, then stop.
    loop_guard: crate::loopguard::LoopGuard,
    /// The soft spend warning is logged once per turn, not per round.
    budget_warned: bool,
    /// A lane is told once that its allowance is nearly spent.
    allowance_warned: bool,
    /// Highest urgency already sent. A long tool call can cross both thresholds.
    time_notice: u8,
    /// Model rounds so far this turn, for the round budget.
    rounds: u32,
    /// The provider already refused one request this turn as over its
    /// context window, and the transcript was compacted to retry it.
    overflow_recovered: bool,
    /// The persisted `seq` of the user message that started the turn — the
    /// turn's address for everything a tool call makes (see
    /// `harness_tools::CallContext`). `None` when nothing is persisted.
    turn_seq: Option<i64>,
}

/// Evidence for one completion reminder, never a verdict on the user's work.
#[derive(Debug, Default, PartialEq, Eq)]
enum Verification {
    #[default]
    Idle,
    Unchecked,
    Failed,
    Checked,
    Reminded,
}

impl Verification {
    fn observe(&mut self, name: &str, args: &str, result: &str) {
        use harness_tools::{EDIT_FILE_TOOL, RUN_SHELL_TOOL, WRITE_FILE_TOOL};
        if *self == Self::Reminded {
            return;
        }
        if (name == EDIT_FILE_TOOL && result.starts_with("edited "))
            || (name == WRITE_FILE_TOOL && result.starts_with("wrote "))
        {
            *self = Self::Unchecked;
        } else if name == RUN_SHELL_TOOL && *self != Self::Idle {
            let Ok(shell) = serde_json::from_str::<harness_tools::shell::ShellArgs>(args) else {
                return;
            };
            match harness_tools::shell::minimize::test_outcome(&shell.command, result) {
                Some(false) => *self = Self::Failed,
                Some(true) => *self = Self::Checked,
                // An arbitrary probe may be a valid check, including a negative
                // one. It cannot by itself clear a known failed check.
                None if *self == Self::Unchecked && result.starts_with("exit_code: ") => {
                    *self = Self::Checked;
                }
                None => {}
            }
        }
    }
}

impl TurnState {
    fn warn_time(&mut self, elapsed: Duration, limit: Duration) {
        let left = limit.saturating_sub(elapsed);
        let (level, advice) = if left <= limit / 5 {
            (2, "Finish saving the requested output now. Run only a short final check and report any gaps.")
        } else if left <= limit / 2 {
            (1, "Save a working result at the requested paths and check it end to end before refining it.")
        } else {
            return;
        };
        if self.nudge.is_some() || self.time_notice >= level {
            return;
        }
        self.time_notice = level;
        let remaining = format!(
            "About {}s left in the external time budget.",
            left.as_secs()
        );
        self.set_nudge(format!("{remaining} {advice}"), remaining);
    }

    /// Arm a corrective for the next request, with the reason a UI shows.
    fn set_nudge(&mut self, text: impl Into<String>, reason: impl Into<String>) {
        self.nudge = Some(ChatMessage::user(text.into()));
        self.nudge_reason = Some(reason.into());
    }
}

/// Frame a result that finished on its own (a fleet the model didn't wait
/// for) as the message that delivers it — marked automatic, like a task.
fn aside_delivery(kind: &str, title: &str, body: &str) -> String {
    let body = harness_core::text::truncate_with_marker(body, 48_000, "\n… [delivery truncated]");
    format!(
        "<background-result kind=\"{kind}\">\n\
         This is the automatic delivery of work that finished in the background ({title}) — \
         not a message from the user. Act on it and continue your work.\n{body}\n\
         </background-result>"
    )
}

impl Agent {
    /// Run one user turn to completion, returning the assistant's final text.
    ///
    /// `on_event` is invoked for streamed tokens and tool activity so callers
    /// can render progress live.
    pub async fn run_turn<F>(
        &mut self,
        user_input: impl Into<String>,
        on_event: F,
    ) -> Result<String, AgentError>
    where
        F: FnMut(&AgentEvent),
    {
        self.run_turn_with_attachments(user_input, Vec::new(), on_event)
            .await
    }

    /// Run one user turn that may carry attachments (images/PDFs/videos dropped
    /// into the chat). Attachments become content parts on the user message;
    /// with none, this is identical to [`Agent::run_turn`].
    pub async fn run_turn_with_attachments<F>(
        &mut self,
        user_input: impl Into<String>,
        attachments: Vec<Attachment>,
        on_event: F,
    ) -> Result<String, AgentError>
    where
        F: FnMut(&AgentEvent),
    {
        let mut on_event = on_event;
        let input = user_input.into();
        let learn = attachments.is_empty();
        self.record_user_message(input.clone(), attachments)?;
        if learn {
            match self.learn_user(&input) {
                Ok(Some(text)) => on_event(&AgentEvent::MemoryNotice { text, saved: true }),
                Ok(None) => {}
                Err(e) => on_event(&AgentEvent::MemoryNotice {
                    text: format!("Memory not saved ({e})"),
                    saved: false,
                }),
            }
        }
        let reply = self.drive_turn(true, &mut on_event).await?;
        if learn {
            match self.assisted(&input, &reply).await {
                Ok(Some(text)) => on_event(&AgentEvent::MemoryNotice { text, saved: true }),
                Ok(None) => {}
                Err(e) => on_event(&AgentEvent::MemoryNotice {
                    text: format!("Memory review skipped ({e})"),
                    saved: false,
                }),
            }
        }
        Ok(reply)
    }

    /// Add a user message to the transcript without running a turn: one whose
    /// own turn never started, which the next turn should still see.
    pub fn record_user_message(
        &mut self,
        text: impl Into<String>,
        attachments: Vec<Attachment>,
    ) -> Result<(), AgentError> {
        let attachments = self.attachments_for_turn(attachments)?;
        self.push(build_user_message(
            text.into(),
            &attachments,
            self.attachments.as_ref(),
        )?)
    }

    /// Retry a turn whose user message is already recorded but whose model call
    /// failed before producing a reply (e.g. a 401 before an API key was set).
    ///
    /// Unlike [`Agent::run_turn_with_attachments`], this appends **no** user
    /// message — it drives the same loop against the existing transcript, so the
    /// user's prompt isn't duplicated in the history (or a fine-tuning export).
    /// Call it only when the trailing message is the user turn to re-attempt.
    pub async fn continue_turn<F>(&mut self, on_event: F) -> Result<String, AgentError>
    where
        F: FnMut(&AgentEvent),
    {
        self.drive_turn(true, on_event).await
    }

    /// Whether background work finished since the last turn and is waiting
    /// to reach the model (a `wait: false` generation or fleet, a background
    /// shell task).
    pub async fn has_pending_deliveries(&self) -> bool {
        if !self.tools.asides().is_empty() {
            return true;
        }
        match self.tools.background_tasks() {
            Some(tasks) => tasks.has_settled_unannounced().await,
            None => false,
        }
    }

    /// Run a turn that starts from background results instead of a user
    /// message: a generation that finished after the turn that queued it
    /// ended would otherwise wait, undelivered, for the user to speak next —
    /// while the model's "I'll show it when it lands" goes unkept. `None`
    /// when nothing is pending (a turn in between already delivered it).
    pub async fn deliver_pending<F>(&mut self, on_event: F) -> Result<Option<String>, AgentError>
    where
        F: FnMut(&AgentEvent),
    {
        if !self.has_pending_deliveries().await {
            return Ok(None);
        }
        self.drive_turn(false, on_event).await.map(Some)
    }

    /// Drive the model/tool loop against the current transcript to a final reply.
    /// Shared by a fresh turn and a retry — the only difference is whether a user
    /// message was pushed first.
    ///
    /// Every terminal failure is also appended to the developer error log (see
    /// [`crate::errlog`]) so it stays debuggable after the UI moved on.
    async fn drive_turn<F>(&mut self, user_turn: bool, on_event: F) -> Result<String, AgentError>
    where
        F: FnMut(&AgentEvent),
    {
        let result = match self.recall(user_turn) {
            Ok(()) => self.drive_turn_inner(on_event).await,
            Err(error) => Err(error),
        };
        if let Err(e) = &result {
            crate::errlog::record(
                self.config.error_log.as_deref(),
                "turn_failed",
                serde_json::json!({
                    "session": self.session_id(),
                    "model": self.config.model,
                    "endpoint": self.client.base_url(),
                    "kind": error_kind(e),
                    "error": e.to_string(),
                    "status": e.llm().and_then(|llm| llm.status()),
                    "detail": e.llm().and_then(|llm| llm.detail()),
                }),
            );
        }
        result
    }

    async fn drive_turn_inner<F>(&mut self, mut on_event: F) -> Result<String, AgentError>
    where
        F: FnMut(&AgentEvent),
    {
        // Skip even hashing large attachments when diagnostics are disabled.
        let tools_hash = self
            .config
            .request_log
            .as_ref()
            .map(|_| self.tool_block().fingerprint());
        let window = self.context_window();
        let budget = budget::prompt_budget(window, self.config.effective_response_reserve());
        let mut continuation = ToolContinuation::for_model(&self.config.model);

        let started = tokio::time::Instant::now();
        self.turn_seq = self.current_turn_seq();
        let mut turn = TurnState {
            turn_seq: self.turn_seq,
            ..TurnState::default()
        };
        self.rounds_last_turn = 0;
        self.stop = None;
        self.reply_truncated = false;
        // A root turn starts its tree's wallet over; lanes spend from it.
        if self.config.depth == 0 {
            if let Some(tree) = &self.config.tree {
                tree.reset();
            }
            if let (Some(checkpoints), Some(turn_seq)) = (&self.config.checkpoints, turn.turn_seq) {
                checkpoints.begin(self.session_id(), turn_seq).await;
            }
        }

        // The stop signal for this turn (a clone, so cancelling it from the host
        // doesn't require the agent lock the turn is holding).
        let cancel = self.cancel.clone();

        // No fixed iteration cap: the loop runs until the model returns a final
        // answer, bounded only by how much fits in the context window.
        loop {
            // Honor a stop requested between model calls (e.g. while tools ran).
            if cancel.is_cancelled() {
                return Ok(String::new());
            }

            // Messages the user sent while the last round ran enter the
            // transcript here — before the next model call — so steering
            // lands mid-work, not after the turn ends. Background commands
            // that finished meanwhile land the same way, so the model never
            // has to poll for them.
            self.drain_interjections(&mut on_event)?;
            self.deliver_settled_tasks(&mut on_event).await?;

            // Make room for the next request, then send it and fold the round's
            // token usage back into the running totals.
            let context = self.fit_context(budget, window, &mut on_event).await?;

            // Stop gracefully at the session's spend ceiling rather than
            // silently running past it.
            if let Some(message) = self.session_budget_stop(self.calibrated(context), &mut turn) {
                self.stop = Some(super::TurnStop::SessionBudget);
                self.push(ChatMessage::assistant(message.clone()))?;
                return Ok(message);
            }
            // Likewise the tree's shared wallet: once the turn's agents have
            // spent it, a lane gets one tool-free call to write up what it
            // has, so its parent receives findings rather than a notice.
            if let Some(reason) = self.tree_budget_stop() {
                self.stop = Some(super::TurnStop::TreeBudget);
                return self
                    .final_report(&reason, turn.rounds, &cancel, &mut on_event)
                    .await;
            }

            // Likewise the turn's round budget: a wrap-up reminder first,
            // then the same final report — a lane that never converges must
            // not spend the fleet's whole allowance, but what it found so
            // far is still worth having.
            turn.rounds += 1;
            self.rounds_last_turn = turn.rounds;
            if let Some(budget) = self.config.round_budget {
                if turn.rounds > budget.stop_at {
                    self.stop = Some(super::TurnStop::RoundBudget(budget.stop_at));
                    let reason = format!(
                        "this task reached its budget of {} model rounds without finishing",
                        budget.stop_at
                    );
                    return self
                        .final_report(&reason, turn.rounds, &cancel, &mut on_event)
                        .await;
                }
                if turn.rounds == budget.wrap_up_at {
                    turn.set_nudge(
                        prompt::WRAP_UP_NUDGE,
                        "round budget nearly spent — asked to wrap up",
                    );
                }
            }
            // A lane near the end of its allowance hears so once, while it
            // can still finish the step it is on and report on purpose
            // rather than by being stopped.
            if !turn.allowance_warned && self.config.depth > 0 {
                let allowance = self
                    .config
                    .tree
                    .as_ref()
                    .and_then(|tree| tree.allowance(self.session_id()));
                if let Some(allowance) = allowance {
                    if allowance.left().saturating_mul(100)
                        <= allowance.cap.saturating_mul(ALLOWANCE_WARN_PERCENT_LEFT)
                    {
                        turn.allowance_warned = true;
                        turn.set_nudge(
                            prompt::allowance_nudge(allowance.left(), allowance.cap),
                            "token allowance nearly spent — asked to wrap up",
                        );
                    }
                }
            }

            // Account for what is sent. The transcript used for fitting
            // still has uncompressed results and no one-shot reminder.
            let (mut outbound, report) = self.prepare_outbound();
            if turn.rounds == 1 {
                let revisions = self.memory_revisions();
                if !revisions.is_empty() {
                    on_event(&AgentEvent::MemoriesUsed { revisions });
                }
            }
            if let Some(limit) = self.config.time_budget {
                turn.warn_time(started.elapsed(), limit);
            }
            let nudge = turn.nudge.take();
            outbound.extend(nudge.clone());
            let base = budget::estimate_prompt_tokens_with_tool_chars(
                &outbound,
                self.tool_block().chars + self.carried_reasoning_chars(&outbound),
            );
            let extra = continuation.fit(&outbound, budget.saturating_sub(self.calibrated(base)));
            let raw_prompt_tokens = base + budget::estimate_tokens_for_chars(extra);
            let prompt_tokens = self.calibrated(raw_prompt_tokens);
            on_event(&AgentEvent::Usage {
                tokens_used: self.tokens_used + prompt_tokens,
                context_tokens: prompt_tokens,
                prompt_tokens_used: self.prompt_tokens_used + prompt_tokens,
                completion_tokens_used: self.completion_tokens_used,
            });

            self.report_compression(&report, &mut on_event);

            let (prefix_diff, tools_changed) = self.classify_prefix(&outbound, tools_hash);
            self.cache_state.begin_request(
                self.last_model_call.map(|t| t.elapsed()),
                tools_changed,
                prefix_diff,
                report.results_compressed,
                nudge.is_some(),
            );
            let outbound_len = outbound.len();

            if let Some(reason) = turn.nudge_reason.take() {
                on_event(&AgentEvent::Nudged { reason });
            }
            if self.config.depth > 0 {
                if let Some(tree) = &self.config.tree {
                    if let Err(reason) = tree.reserve_request(self.session_id()) {
                        self.stop = Some(super::TurnStop::TreeBudget);
                        return self
                            .final_report(&reason, turn.rounds, &cancel, &mut on_event)
                            .await;
                    }
                }
            }
            let reply = self
                .stream_reply(
                    outbound,
                    &self.tool_block().definitions,
                    &mut continuation,
                    &cancel,
                    &mut on_event,
                )
                .await;
            self.last_model_call = Some(std::time::Instant::now());
            let (assembled, mut outcome, rule_hits) = match reply {
                // Our window estimate was optimistic: the provider says the
                // prompt doesn't fit. Ending the turn would make the user
                // re-send (and re-pay for) the same oversized prompt, so
                // compact well below what was refused and try once more.
                Err(e)
                    if !turn.overflow_recovered
                        && e.llm().is_some_and(LlmError::is_context_overflow) =>
                {
                    turn.overflow_recovered = true;
                    continuation = ToolContinuation::default();
                    turn.nudge = nudge;
                    // The refused request isn't a round the model worked.
                    turn.rounds = turn.rounds.saturating_sub(1);
                    self.refused_prompt_tokens = Some(
                        self.refused_prompt_tokens
                            .map_or(prompt_tokens, |seen| seen.min(prompt_tokens)),
                    );
                    let target = prompt_tokens.saturating_mul(OVERFLOW_RETRY_PERCENT) / 100;
                    on_event(&AgentEvent::Compacted {
                        detail: format!(
                            "the provider refused a ~{prompt_tokens}-token prompt as over its \
                             context window; compacting and retrying"
                        ),
                        total: self.compactions(),
                    });
                    self.compact_to_fit(target, super::compaction::Pressure::Hard, &mut on_event)
                        .await?;
                    continue;
                }
                Err(error) => {
                    if self.correct_generation_failure(&error, &mut turn) {
                        continue;
                    }
                    return Err(error);
                }
                Ok(reply) => reply,
            };
            self.rule_history.next_round();

            if cancel.is_cancelled() {
                self.save_rule_history()?;
                return self.finish_cancelled(
                    &assembled,
                    raw_prompt_tokens,
                    prompt_tokens,
                    outcome,
                );
            }

            if matches!(prefix_diff, cache::PrefixDiff::AppendOnly { .. })
                && !tools_changed
                && outcome.model_or(&self.config.model) == self.config.model
            {
                if let Some(usage) = &assembled.usage {
                    self.cache_state.observe(
                        self.config.prompt_cache_ttl,
                        budget::reported_full_prompt(usage),
                        usage.cached_prompt_tokens() as usize,
                    );
                }
            }

            // A stream rule matched. An interrupting one abandons what was
            // written — the point is to correct *before* the output lands — so
            // the partial reply is dropped and the round re-runs carrying the
            // reminder. The spend is still counted: the provider generated
            // those tokens whether or not we keep them.
            let interrupted = self.apply_rule_hits(rule_hits, &mut turn);
            self.save_rule_history()?;
            if interrupted {
                self.account_for_usage(&assembled, raw_prompt_tokens, prompt_tokens, outcome);
                continue;
            }

            outcome = self.account_for_usage(&assembled, raw_prompt_tokens, prompt_tokens, outcome);
            self.log_request(
                prompt_tokens,
                outbound_len,
                &assembled,
                &outcome,
                prefix_diff,
                tools_changed,
            );

            // A round that produced neither prose nor a tool call is
            // re-sampled (nothing is persisted, so re-asking is safe); past
            // the bound the turn fails, so the user learns nothing was done.
            let answered_by = outcome.model_or(&self.config.model);
            if self.resample_empty_round(&assembled, answered_by, &mut turn)? {
                continue;
            }

            self.push(assembled.to_message())?;

            // The exact cumulative + context now that the reply is in the
            // transcript; the UI snaps its live estimate to this.
            on_event(&AgentEvent::Usage {
                tokens_used: self.tokens_used,
                context_tokens: self.context_tokens(),
                prompt_tokens_used: self.prompt_tokens_used,
                completion_tokens_used: self.completion_tokens_used,
            });

            if assembled.tool_calls.is_empty() {
                // A message the user sent while the final reply streamed must
                // be seen before the turn ends: drain it and go around again.
                // Checked before the nudges — a real user message outranks a
                // synthetic corrective.
                if self.drain_interjections(&mut on_event)? {
                    continue;
                }
                // Likewise a background task that finished while the reply
                // streamed: the model asked for that work, so it sees the
                // result before it signs off.
                if self.deliver_settled_tasks(&mut on_event).await? {
                    continue;
                }
                // Otherwise: a corrective, or the final answer. Background
                // work still running (a scheduled check-in, a build) makes an
                // "I'll report back" a promise the delivery will keep, not a
                // stall.
                let waiting_on_background = match self.tools.background_tasks() {
                    Some(tasks) => tasks.running_count().await > 0,
                    None => false,
                };
                match self.nudge_before_ending(&assembled.content, waiting_on_background, &mut turn)
                {
                    true => continue,
                    false => {
                        if waiting_on_background {
                            self.prepare_for_idle(budget);
                        }
                        self.reply_truncated = matches!(
                            assembled.finish_reason.as_deref(),
                            Some("length" | "max_tokens")
                        );
                        return Ok(assembled.content);
                    }
                }
            }

            let loop_stop = self
                .run_tool_calls(&assembled, &mut turn, &mut on_event)
                .await?;

            // An unproductive loop hit the stop line: every round was
            // re-billing the whole context for an identical result, and the
            // nudge didn't break the cycle. End with the state preserved
            // rather than letting it spin.
            if let Some((name, repeats)) = loop_stop {
                self.stop = Some(super::TurnStop::ToolLoop);
                let message = self.loop_stop_message(&name, repeats);
                self.push(ChatMessage::assistant(message.clone()))?;
                return Ok(message);
            }
        }
    }

    /// Whether the tree budget stops this lane here (never the root, whose
    /// own spend the session budget bounds), and why.
    fn tree_budget_stop(&self) -> Option<String> {
        if self.config.depth == 0 {
            return None;
        }
        let reason = self.config.tree.as_ref()?.exhausted(self.session_id())?;
        crate::errlog::record(
            self.config.error_log.as_deref(),
            "tree_budget_exhausted",
            serde_json::json!({
                "session": self.session_id(),
                "depth": self.config.depth,
                "reason": reason,
            }),
        );
        Some(reason)
    }

    /// The one call a turn stopped by a budget still gets: tool-free, with
    /// the stop and an instruction to write up riding along as a nudge
    /// (never persisted). Its reply is the turn's final reply, so a lane's
    /// parent gets findings — what it read, what it concluded, what is left
    /// — instead of the stop notice. Bounded by construction: the turn
    /// returns right after it, whatever the model does. A lane stopped
    /// before it ever did anything has nothing to report and gets the notice
    /// alone: a queue of lanes behind an empty wallet must not each buy a
    /// call to say so.
    async fn final_report<F>(
        &mut self,
        reason: &str,
        rounds_so_far: u32,
        cancel: &CancellationToken,
        on_event: &mut F,
    ) -> Result<String, AgentError>
    where
        F: FnMut(&AgentEvent),
    {
        // A resumed lane stopped on its first round of this turn still has
        // everything it did last time to report on.
        let did_work = rounds_so_far > 0 || self.messages.iter().any(|m| m.role == "assistant");
        if !did_work {
            let notice = format!("Stopped before starting: {reason}.");
            self.push(ChatMessage::assistant(notice.clone()))?;
            return Ok(notice);
        }
        crate::errlog::record(
            self.config.error_log.as_deref(),
            "final_report",
            serde_json::json!({
                "session": self.session_id(),
                "depth": self.config.depth,
                "reason": reason,
            }),
        );
        on_event(&AgentEvent::Nudged {
            reason: format!("stopped: {reason} — asked for its final report"),
        });
        if self.config.depth > 0 {
            if let Some(tree) = &self.config.tree {
                tree.reserve_report();
            }
        }
        let (mut outbound, report) = self.prepare_outbound();
        outbound.push(ChatMessage::user(prompt::final_report_nudge(reason)));
        let raw_prompt_tokens = budget::estimate_prompt_tokens_with_tool_chars(
            &outbound,
            self.carried_reasoning_chars(&outbound),
        );
        let prompt_tokens = self.calibrated(raw_prompt_tokens);
        self.report_compression(&report, on_event);
        let outbound_len = outbound.len();
        self.cache_state.begin_request(
            self.last_model_call.map(|t| t.elapsed()),
            true,
            cache::PrefixDiff::First,
            report.results_compressed,
            true,
        );
        let (assembled, outcome, _) = self
            .stream_reply(
                outbound,
                &[],
                &mut ToolContinuation::default(),
                cancel,
                on_event,
            )
            .await?;
        self.last_model_call = Some(std::time::Instant::now());
        self.rule_history.next_round();
        if cancel.is_cancelled() {
            self.save_rule_history()?;
            return self.finish_cancelled(&assembled, raw_prompt_tokens, prompt_tokens, outcome);
        }
        let outcome = self.account_for_usage(&assembled, raw_prompt_tokens, prompt_tokens, outcome);
        // Logged as a first request: a one-off with no tools is no cache
        // diagnostic worth relating to the rounds before it.
        self.log_request(
            prompt_tokens,
            outbound_len,
            &assembled,
            &outcome,
            cache::PrefixDiff::First,
            true,
        );
        // A model that answers the write-up with a tool call it can't make
        // (or nothing) still leaves the parent a truthful notice.
        let text = match assembled.content.trim() {
            "" => format!("Stopped: {reason}. The work so far is in the transcript above."),
            report => report.to_string(),
        };
        self.push(ChatMessage::assistant(text.clone()))?;
        on_event(&AgentEvent::Usage {
            tokens_used: self.tokens_used,
            context_tokens: self.context_tokens(),
            prompt_tokens_used: self.prompt_tokens_used,
            completion_tokens_used: self.completion_tokens_used,
        });
        Ok(text)
    }

    /// Fold matched stream rules into the turn: arm their reminder for the
    /// next request, and report whether the reply just streamed must be
    /// discarded and re-run.
    ///
    fn apply_rule_hits(&mut self, hits: Vec<crate::rules::RuleHit>, turn: &mut TurnState) -> bool {
        if hits.is_empty() {
            return false;
        }
        let admitted = self.rule_history.admit(hits, &self.rules);
        if admitted.is_empty() {
            return false;
        }
        let reminder = admitted
            .iter()
            .map(|hit| hit.reminder())
            .collect::<Vec<_>>()
            .join("\n");
        let names = admitted
            .iter()
            .map(|hit| hit.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        turn.set_nudge(reminder, format!("stream rule matched: {names}"));
        admitted.iter().any(|hit| hit.interrupt)
    }

    /// Emit the per-request compression event when a pass actually saved
    /// something, folding the saving into the session total.
    fn report_compression<F>(
        &mut self,
        report: &super::compression::CompressionReport,
        on_event: &mut F,
    ) where
        F: FnMut(&AgentEvent),
    {
        if report.saved_chars == 0 {
            return;
        }
        let saved_tokens = self.calibrated(budget::estimate_tokens_for_chars(report.saved_chars));
        self.tokens_saved += saved_tokens;
        on_event(&AgentEvent::Compression {
            mode: self.config.compression.as_str().to_string(),
            saved_tokens,
            total_saved_tokens: self.tokens_saved,
            results_compressed: report.results_compressed,
        });
    }

    /// End a turn the user stopped mid-stream.
    ///
    /// Persists only the partial prose — a half-formed tool call would be
    /// malformed and must never be replayed — and still counts the spend: the
    /// provider processed the prompt and generated this much whether or not a
    /// final usage chunk arrived. Returns the partial text so the UI settles
    /// to an ordinary reply rather than an error.
    fn finish_cancelled(
        &mut self,
        assembled: &AssembledMessage,
        raw_prompt_tokens: usize,
        prompt_tokens: usize,
        outcome: super::CallOutcome,
    ) -> Result<String, AgentError> {
        if !assembled.content.is_empty() {
            self.push(ChatMessage::assistant(assembled.content.clone()))?;
        }
        if assembled.usage.is_some()
            || !assembled.content.is_empty()
            || !assembled.tool_calls.is_empty()
        {
            self.account_for_usage(assembled, raw_prompt_tokens, prompt_tokens, outcome);
        }
        Ok(assembled.content.clone())
    }

    /// The reply that ends a turn spinning on an identical tool call, and the
    /// developer-log entry that goes with it.
    fn loop_stop_message(&self, name: &str, repeats: u32) -> String {
        crate::errlog::record(
            self.config.error_log.as_deref(),
            "loop_detected",
            serde_json::json!({
                "session": self.session_id(),
                "model": self.config.model,
                "tool": name,
                "repeats": repeats,
            }),
        );
        format!(
            "I stopped after `{name}` returned the same result {repeats} times \
             for identical arguments."
        )
    }

    /// Whether the session's spend ceiling stops the turn here, and the
    /// message to end on. Also logs the soft warning, once per turn.
    fn session_budget_stop(&self, prompt_tokens: usize, turn: &mut TurnState) -> Option<String> {
        let budget = self.config.budget?;
        if self.tokens_used + prompt_tokens > budget.max_session_tokens {
            let message = format!(
                "Session token budget reached (~{} used of {} allowed; the next \
                 call needs ~{prompt_tokens} more). Stopping here so spending \
                 stays inside the cap. All work so far is saved — raise the \
                 budget or start a new session to continue.",
                self.tokens_used, budget.max_session_tokens
            );
            crate::errlog::record(
                self.config.error_log.as_deref(),
                "budget_exhausted",
                serde_json::json!({
                    "session": self.session_id(),
                    "model": self.config.model,
                    "tokens_used": self.tokens_used,
                    "max_session_tokens": budget.max_session_tokens,
                }),
            );
            return Some(message);
        }
        if !turn.budget_warned && self.tokens_used >= budget.warn_threshold() {
            turn.budget_warned = true;
            crate::errlog::record(
                self.config.error_log.as_deref(),
                "budget_warning",
                serde_json::json!({
                    "session": self.session_id(),
                    "tokens_used": self.tokens_used,
                    "max_session_tokens": budget.max_session_tokens,
                }),
            );
        }
        None
    }

    /// Fingerprint what's about to be sent and classify it against the previous
    /// request, so a cache miss is attributable (append-only requests are the
    /// shape a provider prefix cache rewards). Skipped entirely when no request
    /// log is configured — hashing an image-bearing transcript is megabytes of
    /// JSON per round, for a diagnostic nobody asked for.
    fn classify_prefix(
        &mut self,
        outbound: &[ChatMessage],
        tools_hash: Option<u64>,
    ) -> (cache::PrefixDiff, bool) {
        let Some(tools_hash) = tools_hash else {
            return (cache::PrefixDiff::First, false);
        };
        let request_hashes = cache::fingerprints(outbound);
        let prefix_diff = cache::diff_prefix(&self.prev_request_hashes, &request_hashes);
        let tools_changed = self.prev_tools_hash.is_some_and(|prev| prev != tools_hash);
        self.prev_request_hashes = request_hashes;
        self.prev_tools_hash = Some(tools_hash);
        (prefix_diff, tools_changed)
    }

    /// These failures can arrive before the HTTP 200 or inside the stream.
    /// Share the consecutive-empty budget with hubs that still send a bare stop.
    fn correct_generation_failure(&self, error: &AgentError, turn: &mut TurnState) -> bool {
        let Some(code) = error.llm().and_then(LlmError::gemini_generation_failure) else {
            return false;
        };
        if turn.empty_rounds >= MAX_EMPTY_RESAMPLES {
            return false;
        }
        let reminder = match code {
            "MALFORMED_FUNCTION_CALL" | "TOO_MANY_TOOL_CALLS" => prompt::MALFORMED_CALL_NUDGE,
            "EMPTY_RESPONSE"
            | "MALFORMED_RESPONSE"
            | "MISSING_FINISH_REASON"
            | "INVALID_STREAM_EVENT" => prompt::EMPTY_REPLY_NUDGE,
            _ => return false,
        };
        turn.empty_rounds += 1;
        crate::errlog::record(
            self.config.error_log.as_deref(),
            "generation_corrected",
            serde_json::json!({"session": self.session_id(), "model": self.config.model, "reason": code}),
        );
        turn.set_nudge(reminder, format!("Gemini generation failed: {code}"));
        true
    }

    /// Even a clean stop can be empty. A gateway may buffer a tool call
    /// and drop it at the cap, so check usage as well as the finish reason.
    fn resample_empty_round(
        &self,
        assembled: &AssembledMessage,
        model: &str,
        turn: &mut TurnState,
    ) -> Result<bool, AgentError> {
        if assembled.finish_reason.as_deref() == Some("content_filter") {
            return Err(AgentError::ContentFiltered {
                model: model.to_owned(),
            });
        }
        if !assembled.content.trim().is_empty() || !assembled.tool_calls.is_empty() {
            turn.empty_rounds = 0;
            return Ok(false);
        }
        let cap = self.config.effective_response_reserve();
        let spent_the_cap = assembled
            .usage
            .as_ref()
            .is_some_and(|usage| cap > 0 && usage.completion_tokens as usize >= cap);
        let output_cap = (spent_the_cap
            || matches!(
                assembled.finish_reason.as_deref(),
                Some("length" | "max_tokens")
            ))
        .then_some(cap);
        let limit = if output_cap.is_some() {
            MAX_CAP_RESAMPLES
        } else {
            MAX_EMPTY_RESAMPLES
        };
        if turn.empty_rounds >= limit {
            return Err(AgentError::EmptyReply {
                attempts: turn.empty_rounds + 1,
                model: model.to_owned(),
                output_cap,
            });
        }
        turn.empty_rounds += 1;
        crate::errlog::record(
            self.config.error_log.as_deref(),
            "empty_reply_resampled",
            serde_json::json!({
                "session": self.session_id(),
                "model": model,
                "attempt": turn.empty_rounds,
                "max_attempts": limit,
                "finish_reason": assembled.finish_reason,
                "saw_reasoning": assembled.saw_reasoning,
                "completion_tokens": assembled.usage.map(|usage| usage.completion_tokens),
                "reasoning_tokens": assembled.usage.and_then(|usage| usage.reasoning_tokens()),
                "output_cap_hit": output_cap,
            }),
        );
        if let Some(cap) = output_cap {
            turn.set_nudge(
                prompt::output_cap_nudge(cap),
                "the reply hit its output-token limit before anything arrived",
            );
        } else {
            turn.set_nudge(
                prompt::EMPTY_REPLY_NUDGE,
                "the reply contained no text or tool call",
            );
        }
        Ok(true)
    }

    /// The model answered in prose with no tool call. Arm a one-shot corrective
    /// if this looks like a turn ending prematurely, returning whether to go
    /// around again; `false` means the reply is the final answer.
    ///
    /// Each corrective fires at most once per turn and is never persisted, so
    /// it stays out of both the stored transcript and the visible chat.
    fn nudge_before_ending(
        &self,
        reply: &str,
        waiting_on_background: bool,
        turn: &mut TurnState,
    ) -> bool {
        // A non-interrupting stream rule lets this reply land, then asks for one
        // more round carrying its correction.
        if turn.nudge.is_some() {
            return true;
        }
        // "I'll go and do X" with no call to actually do it.
        if !turn.intent_nudged
            && !waiting_on_background
            && prompt::looks_like_unfulfilled_intent(reply)
        {
            turn.intent_nudged = true;
            turn.set_nudge(
                prompt::INTENT_NUDGE,
                "the reply announced work without doing it",
            );
            return true;
        }
        // Ending while this turn's own plan has unfinished items is almost
        // always a stall (a failed step made the model give up); one chance to
        // continue or tidy the checklist.
        if !turn.plan_nudged && turn.plan_open {
            turn.plan_nudged = true;
            turn.set_nudge(prompt::PLAN_STALL_NUDGE, "the plan still has open items");
            return true;
        }
        if !waiting_on_background && !turn.budget_warned && turn.time_notice < 2 {
            let reason = match turn.verification {
                Verification::Unchecked => "No shell check ran after the last edit.",
                Verification::Failed => "A build or test reported a failure.",
                _ => return false,
            };
            turn.verification = Verification::Reminded;
            turn.set_nudge(
                format!(
                    "{reason} If allowed and useful, check the changed behavior with a focused \
                     example. Respect the user's constraints. If already verified or blocked, \
                     report the evidence or gap and finish."
                ),
                reason,
            );
            return true;
        }
        false
    }

    /// Take the turn's workspace checkpoint if this is its first mutation
    /// (see [`crate::checkpoint`]), telling the user when there isn't one.
    async fn checkpoint_before_mutation<F>(&self, on_event: &mut F)
    where
        F: FnMut(&AgentEvent),
    {
        let Some(checkpoints) = &self.config.checkpoints else {
            return;
        };
        if let Err(reason) = checkpoints.before_mutation().await {
            on_event(&AgentEvent::CheckpointSkipped { reason });
        }
    }

    /// Run every tool call in a reply, recording results (and any images they
    /// produced) into the transcript. Returns the loop-guard's stop verdict
    /// when identical calls have repeated past the line.
    ///
    /// Every call is gated and parsed first (approval prompts stay sequential
    /// and nothing runs until the last one is answered), then the calls run
    /// in waves — shared tools together, exclusive tools alone (see
    /// [`super::tools::plan_waves`]) — and finally the results are folded
    /// into the transcript in the order the model made the calls, so the
    /// provider sees one `tool` message per call in the order it asked.
    async fn run_tool_calls<F>(
        &mut self,
        assembled: &AssembledMessage,
        turn: &mut TurnState,
        on_event: &mut F,
    ) -> Result<Option<(String, u32)>, AgentError>
    where
        F: FnMut(&AgentEvent),
    {
        // A reply cut off at the response token limit leaves its trailing tool
        // call's JSON unfinished (e.g. a large `write_file`).
        let reply_truncated = matches!(
            assembled.finish_reason.as_deref(),
            Some("length" | "max_tokens")
        );
        let calls = &assembled.tool_calls;

        let page = self.result_page_bytes(calls);
        let page_for = |name: &str| page.filter(|_| super::results::shares_result_budget(name));
        let mut prepared = Vec::with_capacity(calls.len());
        for (index, call) in calls.iter().enumerate() {
            if self.cancel.is_cancelled() {
                break;
            }
            let page_bytes = page_for(&call.function.name);
            prepared.push(
                self.prepare_tool(
                    index,
                    call,
                    reply_truncated,
                    turn.turn_seq,
                    page_bytes,
                    on_event,
                )
                .await,
            );
        }

        self.publish_fork_source(calls);
        let waves = super::tools::plan_waves(calls, |name| self.concurrency_of(name));
        let mut results = vec![None; calls.len()];
        let mut prepared: Vec<Option<super::tools::PreparedCall>> =
            prepared.into_iter().map(Some).collect();
        for wave in waves {
            if self.cancel.is_cancelled() {
                break;
            }
            if wave
                .iter()
                .any(|&i| self.concurrency_of(&calls[i].function.name) == Concurrency::Exclusive)
            {
                self.checkpoint_before_mutation(on_event).await;
            }
            if self.cancel.is_cancelled() {
                break;
            }
            let batch: Vec<_> = wave
                .into_iter()
                .filter_map(|i| prepared[i].take())
                .collect();
            for (index, result) in self.run_wave(batch, on_event).await {
                results[index] = Some(result);
            }
        }

        let mut loop_stop = None;
        // Images wait until every call in the round has its result: a user
        // message between two results of one reply leaves the later call
        // unanswered as far as the provider is concerned, a 400 that fails
        // this turn and every later one on the same transcript.
        let mut image_followups: Vec<Vec<String>> = Vec::new();
        for (call, result) in calls.iter().zip(results) {
            // A call whose task vanished (a panicking tool) still owes the
            // model a result, or the provider rejects the unpaired call.
            use super::StoredAs;
            let (kind, result) = match result {
                Some(Ok(text)) => (StoredAs::Normal, text),
                Some(Err(error)) => (StoredAs::FailedTool, error),
                None if self.cancel.is_cancelled() => (
                    StoredAs::FailedTool,
                    "tool cancelled before execution".into(),
                ),
                None => (
                    StoredAs::FailedTool,
                    super::tools::CRASHED_RESULT.to_owned(),
                ),
            };
            if self.config.remind_verification {
                turn.verification
                    .observe(&call.function.name, &call.function.arguments, &result);
            }
            match turn
                .loop_guard
                .observe(&call.function.name, &call.function.arguments, &result)
            {
                crate::loopguard::LoopVerdict::Fine => {}
                crate::loopguard::LoopVerdict::Nudge => {
                    turn.set_nudge(
                        prompt::LOOP_NUDGE,
                        "the same tool call repeated with the same result",
                    );
                }
                crate::loopguard::LoopVerdict::Stop { name, repeats } => {
                    loop_stop = Some((name, repeats));
                }
            }
            // Track the latest plan state from successful `update_plan` calls
            // (invalid arguments were rejected, so they changed nothing).
            if call.function.name == harness_tools::PLAN_TOOL {
                if let Some(items) = harness_tools::parse_plan_arguments(&call.function.arguments) {
                    turn.plan_open = harness_tools::plan_is_open(&items);
                }
            }
            let name = &call.function.name;
            let result = self.park_oversized(name, result, page_for(name));
            // A tool that produced an image (e.g. the preview screenshot) marks
            // it in-band; the `tool` role is text-only, so the image rides in
            // as a user message after the round's results.
            match harness_core::attach::extract_image_markers(&result, "(image attached below)") {
                Some((cleaned, paths)) => {
                    self.push_with(ChatMessage::tool_result(call.id.clone(), cleaned), kind)?;
                    for path in &paths {
                        on_event(&AgentEvent::ImageAttached { path: path.clone() });
                    }
                    image_followups.push(paths);
                }
                None => self.push_with(ChatMessage::tool_result(call.id.clone(), result), kind)?,
            }
        }
        for paths in &image_followups {
            self.push_tool_images(paths)?;
        }
        Ok(loop_stop)
    }

    /// Deliver the final output of every background task that finished since
    /// the last check, each as its own framed user message, so the model
    /// reads results it asked for without polling `task_output`. Returns
    /// whether anything was delivered, so a turn about to end can go one
    /// more round instead.
    async fn deliver_settled_tasks<F>(&mut self, on_event: &mut F) -> Result<bool, AgentError>
    where
        F: FnMut(&AgentEvent),
    {
        let mut delivered = false;
        for aside in self.tools.asides().take_all() {
            self.push_synthetic(ChatMessage::user(aside_delivery(
                &aside.kind,
                &aside.title,
                &aside.body,
            )))?;
            on_event(&AgentEvent::AsideDelivered {
                kind: aside.kind,
                title: aside.title,
            });
            delivered = true;
        }
        let Some(tasks) = self.tools.background_tasks().cloned() else {
            return Ok(delivered);
        };
        let settled = tasks.take_settled_unannounced().await;
        if settled.is_empty() {
            return Ok(delivered);
        }
        for task in settled {
            let output = match tasks.output(task.id).await {
                Ok(text) => text,
                Err(e) => format!("(output unavailable: {e})"),
            };
            self.push_synthetic(ChatMessage::user(prompt::background_task_delivery(
                task.id,
                &task.command,
                task.exit.code,
                &output,
            )))?;
            on_event(&AgentEvent::BackgroundTaskDone {
                task_id: task.id,
                command: task.command,
                exit_code: task.exit.code,
            });
        }
        Ok(true)
    }

    /// Move everything the user sent mid-turn into the transcript, each as
    /// its own user message (FIFO, never merged — see [`crate::interject`]).
    /// Returns whether anything was drained, so the caller can force another
    /// model round when the turn was about to end. Each one is announced
    /// with [`AgentEvent::Interjected`] once it is in the transcript.
    fn drain_interjections(
        &mut self,
        on_event: &mut impl FnMut(&AgentEvent),
    ) -> Result<bool, AgentError> {
        let pending = self.interjections.take_all();
        let drained = !pending.is_empty();
        for text in pending {
            self.push(ChatMessage::user(prompt::clip_interjection(&text)))?;
            on_event(&AgentEvent::Interjected { text });
        }
        Ok(drained)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use harness_llm::OxenClient;
    use harness_store::HistoryStore;
    use harness_tools::ToolRegistry;

    use crate::test_support::{
        fast_retry, retry_test_agent, sse_prose, sse_snap_call, test_session,
    };
    use crate::{Agent, AgentConfig, AgentEvent};
    use tokio_util::sync::CancellationToken;

    use super::*;

    #[test]
    fn verification_tracks_successful_edits_and_distinguishes_probes_from_failed_checks() {
        use Verification::*;
        let mut state = Idle;
        state.observe("edit_file", "{}", "tool error: not read");
        state.observe("run_shell", r#"{"command":"pytest"}"#, "exit_code: 1");
        assert_eq!(state, Idle);
        state.observe("edit_file", "{}", "edited src/app.ts");
        assert_eq!(state, Unchecked);
        state.observe(
            "run_shell",
            r#"{"command":"grep debug app.ts"}"#,
            "exit_code: 1",
        );
        assert_eq!(state, Checked);
        state.observe("run_shell", r#"{"command":"npm test"}"#, "exit_code: 1");
        assert_eq!(state, Failed);
        state.observe("run_shell", r#"{"command":"git status"}"#, "exit_code: 0");
        assert_eq!(state, Failed);
        state.observe("run_shell", r#"{"command":"npm test"}"#, "exit_code: 0");
        assert_eq!(state, Checked);
        state.observe(
            "run_shell",
            r#"{"command":"pytest | tail"}"#,
            "exit_code: 0\nFAILED checks.py\n",
        );
        assert_eq!(state, Failed);
        state.observe("write_file", "{}", "wrote 3 bytes to src/api.ts");
        assert_eq!(state, Unchecked);
        state.observe(
            "run_shell",
            r#"{"command":"npx tsc --noEmit 2>&1 | tail"}"#,
            "exit_code: 0\napi.ts(1,1): error TS2322: incompatible types",
        );
        assert_eq!(state, Failed);
        state.observe("write_file", "{}", "wrote 4 bytes to src/api.ts");
        state.observe(
            "run_shell",
            r#"{"command":"python smoke.py"}"#,
            "exit_code: 0",
        );
        assert_eq!(state, Checked);
    }

    #[tokio::test]
    async fn unattended_edits_get_only_one_opportunity_to_verify_before_finishing() {
        let mut server = mockito::Server::new_async().await;
        let call = crate::test_support::sse_tool_call(
            "w",
            "write_file",
            serde_json::json!({"path":"report.txt","contents":"new"}),
        );
        for (pattern, body) in [
            (".*", call),
            ("wrote 3 bytes", sse_prose("Saved.")),
            (
                "after the last edit",
                sse_prose("Saved. Verification unavailable."),
            ),
        ] {
            server
                .mock("POST", "/chat/completions")
                .match_body(mockito::Matcher::Regex(pattern.into()))
                .with_header("content-type", "text/event-stream")
                .with_body(body)
                .create_async()
                .await;
        }
        let dir = tempfile::tempdir().unwrap();
        let tools =
            ToolRegistry::default_for_workspace(harness_tools::Workspace::new(dir.path()).unwrap());
        let config = AgentConfig {
            remind_verification: true,
            ..AgentConfig::default()
        };
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, &config.model);
        let client = OxenClient::new(server.url(), "key", &config.model);
        let mut agent = Agent::new(client, tools, store, session, config).unwrap();
        let mut nudges = 0;
        let reply = agent
            .run_turn("write a report", |event| {
                if matches!(event, AgentEvent::Nudged { .. }) {
                    nudges += 1;
                }
            })
            .await
            .unwrap();
        assert_eq!(reply, "Saved. Verification unavailable.");
        assert_eq!(nudges, 1);
        assert_eq!(
            agent.messages().iter().filter(|m| m.role == "user").count(),
            1
        );
    }

    #[test]
    fn time_notices_skip_missed_thresholds_and_defer_to_pending_corrections() {
        fn notice(turn: &mut TurnState, elapsed: u64) -> Option<String> {
            turn.warn_time(Duration::from_secs(elapsed), Duration::from_secs(100));
            turn.nudge.take().map(|n| n.content_text().unwrap())
        }

        let mut turn = TurnState::default();
        assert_eq!(notice(&mut turn, 49), None);
        assert!(notice(&mut turn, 50).unwrap().contains("50s"));
        assert_eq!(notice(&mut turn, 79), None);
        turn.set_nudge("correct", "other");
        assert_eq!(notice(&mut turn, 80).as_deref(), Some("correct"));
        assert!(notice(&mut turn, 81).unwrap().contains("19s"));
        assert_eq!(notice(&mut turn, 120), None);

        let mut jumped = TurnState::default();
        assert!(notice(&mut jumped, 95).unwrap().contains("5s"));
        assert_eq!(notice(&mut jumped, 99), None);
    }

    #[tokio::test]
    async fn commands_and_reads_share_room_and_each_failure_keeps_its_last_line() {
        use harness_tools::{CallContext, ToolError, TypedTool};

        struct BuildLog;
        #[async_trait::async_trait]
        impl TypedTool for BuildLog {
            const NAME: &'static str = "run_shell";
            type Args = serde_json::Value;
            fn description(&self) -> &str {
                "build"
            }
            fn concurrency(&self) -> Concurrency {
                Concurrency::Exclusive
            }
            async fn run(&self, _: Self::Args, call: &CallContext) -> Result<String, ToolError> {
                Ok(log(call.call_id.as_deref().unwrap()))
            }
        }
        fn log(id: &str) -> String {
            format!("exit_code: 1\n{}\nfailed {id}", "🦀".repeat(6000))
        }

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("input"), "row\n".repeat(1800)).unwrap();
        let workspace = harness_tools::Workspace::new(dir.path()).unwrap();
        let tools = ToolRegistry::default_for_workspace(workspace)
            .only(&["read_file", "retrieve_original"])
            .with_typed(BuildLog);
        let overflow = tools.overflow_store().unwrap().clone();
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "m");
        let mut agent = Agent::new(
            OxenClient::new("http://localhost", "key", "m"),
            tools,
            store,
            session,
            AgentConfig {
                system_prompt: None,
                context_window: Some(8192),
                response_reserve: Some(1024),
                ..Default::default()
            },
        )
        .unwrap();
        let tool_calls = (0..5)
            .map(|i| harness_llm::ToolCall {
                id: format!("c{i}"),
                kind: "function".into(),
                function: harness_llm::FunctionCall {
                    name: if i == 0 { "read_file" } else { "run_shell" }.into(),
                    arguments: r#"{"path":"input"}"#.into(),
                },
            })
            .collect::<Vec<_>>();
        agent
            .push(ChatMessage::assistant_with_tools(
                String::new(),
                tool_calls.clone(),
            ))
            .unwrap();
        let reply = AssembledMessage {
            tool_calls,
            ..Default::default()
        };
        agent
            .run_tool_calls(&reply, &mut TurnState::default(), &mut |_| {})
            .await
            .unwrap();
        assert!(
            agent.context_tokens() <= 7168,
            "used {}",
            agent.context_tokens()
        );
        for (i, result) in agent.messages()[1..].iter().enumerate() {
            let text = result.content_text().unwrap();
            if i == 0 {
                assert!(text.contains("continue with offset="));
            } else {
                let id = format!("c{i}");
                let hash = harness_compress::ccr::hash_content(&log(&id));
                assert!(text.starts_with("exit_code: 1"));
                assert!(text.contains(&format!("failed {id}")));
                assert!(text.contains(&hash));
                assert_eq!(overflow.get(&hash).unwrap(), log(&id));
            }
        }
    }

    #[tokio::test]
    async fn parallel_reads_page_at_the_source_and_fit_a_small_window() {
        check_parallel_reads(4).await;
    }

    #[tokio::test]
    async fn a_dozen_reads_still_share_the_same_window() {
        check_parallel_reads(12).await;
    }

    async fn check_parallel_reads(count: usize) {
        let dir = tempfile::tempdir().unwrap();
        let mut calls = Vec::new();
        for i in 0..count {
            let path = format!("file{i}.txt");
            std::fs::write(
                dir.path().join(&path),
                format!("start-{i}\n{}", "读取配置🦀\n".repeat(650)),
            )
            .unwrap();
            calls.push(serde_json::json!({
                "index": i,
                "id": format!("r{i}"),
                "function": {
                    "name": "read_file",
                    "arguments": serde_json::json!({"path": path}).to_string(),
                },
            }));
        }
        let mut server = mockito::Server::new_async().await;
        let chunk = serde_json::json!({
            "choices": [{"index": 0, "delta": {"tool_calls": calls}, "finish_reason": "tool_calls"}]
        });
        let first = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(format!("data: {chunk}\n\ndata: [DONE]\n\n"))
            .expect(1)
            .create_async()
            .await;
        let second = server
            .mock("POST", "/chat/completions")
            .match_request(move |req| {
                let body: serde_json::Value = serde_json::from_slice(req.body().unwrap()).unwrap();
                let results: Vec<_> = body["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|m| m["role"] == "tool")
                    .collect();
                results.len() == count
                    && results.iter().enumerate().all(|(i, r)| {
                        r["tool_call_id"] == format!("r{i}")
                            && r["content"].as_str().is_some_and(|s| {
                                s.contains(&format!("start-{i}"))
                                    && s.contains("continue with offset=")
                            })
                    })
            })
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("all visible"))
            .expect(1)
            .create_async()
            .await;
        let tools =
            ToolRegistry::default_for_workspace(harness_tools::Workspace::new(dir.path()).unwrap());
        let files = tools.files().unwrap().clone();
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "m");
        let mut agent = Agent::new(
            OxenClient::new(server.url(), "key", "m"),
            tools,
            store,
            session,
            AgentConfig {
                model: "m".into(),
                system_prompt: None,
                context_window: Some(8_192),
                response_reserve: Some(1_024),
                ..Default::default()
            },
        )
        .unwrap();
        let reply = agent.run_turn("compare the files", |_| {}).await.unwrap();
        assert_eq!(reply, "all visible");
        assert!(agent.context_tokens() <= 7168);
        for i in 0..count {
            let path = dir.path().join(format!("file{i}.txt"));
            assert_eq!(files.unseen_around(&path, 1, 1), None);
            assert!(files.unseen_around(&path, 651, 651).is_some());
        }
        first.assert_async().await;
        second.assert_async().await;
    }

    #[tokio::test]
    async fn a_round_budget_nudges_then_stops_a_turn_that_never_converges() {
        let mut server = mockito::Server::new_async().await;
        let log = tempfile::NamedTempFile::new().unwrap();
        let expected = Arc::new(std::sync::OnceLock::new());
        let observed = expected.clone();
        // Every round calls the same tool; nothing ever converges.
        let calls = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_snap_call())
            .expect(3)
            .create_async()
            .await;
        // Past the cap the turn gets one tool-free call to write up; the
        // reminder names the cap, and the reply is the turn's final text.
        let report = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("budget of 3 model rounds".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body_from_request(move |request| {
                let body: serde_json::Value =
                    serde_json::from_slice(request.body().unwrap()).unwrap();
                let messages: Vec<ChatMessage> =
                    serde_json::from_value(body["messages"].clone()).unwrap();
                observed
                    .set(budget::estimate_prompt_tokens(&messages, &[]))
                    .unwrap();
                sse_prose("what I found before the cap").into_bytes()
            })
            .expect(1)
            .create_async()
            .await;
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let config = AgentConfig {
            system_prompt: None,
            request_log: Some(log.path().to_owned()),
            round_budget: Some(crate::config::RoundBudget {
                wrap_up_at: 2,
                stop_at: 3,
            }),
            ..AgentConfig::default()
        };
        // No `snap` tool is registered: every round gets an "unknown tool"
        // result and the model calls again.
        let mut agent = Agent::new(client, ToolRegistry::new(), store, session, config).unwrap();
        let text = agent.run_turn("go", |_| {}).await.unwrap();
        calls.assert_async().await;
        report.assert_async().await;
        assert_eq!(text, "what I found before the cap");
        let logged = std::fs::read_to_string(log.path()).unwrap();
        let rows: Vec<serde_json::Value> = logged
            .lines()
            .map(|row| serde_json::from_str(row).unwrap())
            .collect();
        // The wrap-up request and the tool-free report each include a
        // one-shot reminder that is absent from the stored messages.
        assert_eq!(rows[1]["messages"], 4);
        assert_eq!(rows[3]["est_prompt_tokens"], *expected.get().unwrap());
        assert_eq!(agent.turn_stop(), Some(crate::TurnStop::RoundBudget(3)));
        assert!(
            !agent.stopped_by_budget(),
            "a round cap is not a spent wallet"
        );
        // The loop guard would also have caught this eventually, but the
        // budget got there first: three rounds, not six.
    }

    /// A lane that has spent most of its allowance is told once, before
    /// the next request, to finish the step and report; the reminder rides
    /// along with that request and is never persisted.
    #[tokio::test]
    async fn a_lane_near_its_allowance_is_told_to_wrap_up() {
        let mut server = mockito::Server::new_async().await;
        let work = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(crate::test_support::sse_tool_call_with_usage(
                "c1", "snap", 8_500, 50,
            ))
            .expect(1)
            .create_async()
            .await;
        let wrapped = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex(
                "about 1450 tokens of your 10000-token allowance left".into(),
            ))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(crate::test_support::sse_prose(
                "wrapping up: here is the report",
            ))
            .expect(1)
            .create_async()
            .await;
        let tree = Arc::new(crate::TreeBudget::new(crate::TreeLimits {
            max_tokens: 10_000,
            ..Default::default()
        }));
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        tree.expect_lanes(None, 1);
        tree.open_lane(None, &session);
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let config = AgentConfig {
            system_prompt: None,
            depth: 1,
            tree: Some(tree.clone()),
            ..AgentConfig::default()
        };
        let mut lane = Agent::new(client, ToolRegistry::new(), store, session, config).unwrap();
        let mut nudges = Vec::new();
        let text = lane
            .run_turn("go", |e| {
                if let AgentEvent::Nudged { reason } = e {
                    nudges.push(reason.clone());
                }
            })
            .await
            .unwrap();
        work.assert_async().await;
        wrapped.assert_async().await;
        assert_eq!(text, "wrapping up: here is the report");
        assert_eq!(
            nudges,
            vec!["token allowance nearly spent — asked to wrap up"]
        );
        assert!(lane.turn_stop().is_none(), "it finished on its own");
        assert!(
            !lane.messages().iter().any(|m| m
                .content_text()
                .unwrap_or_default()
                .contains("allowance left")),
            "the reminder is not persisted"
        );
    }

    /// A lane resumed into a spent wallet did its work last time: it still
    /// gets the report call, not the "before starting" notice.
    #[tokio::test]
    async fn a_resumed_lane_stopped_at_once_still_reports_its_earlier_work() {
        let mut server = mockito::Server::new_async().await;
        let report = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex(
                "Tools are no longer available".into(),
            ))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(crate::test_support::sse_prose("what I found last time"))
            .expect(1)
            .create_async()
            .await;
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        for m in [
            serde_json::json!({"role": "user", "content": "read the three files"}),
            serde_json::json!({"role": "assistant", "content": "read two of them: both fine"}),
        ] {
            store.append_message(&session, &m).unwrap();
        }
        let tree = Arc::new(crate::TreeBudget::new(crate::TreeLimits {
            max_tokens: 1,
            ..Default::default()
        }));
        tree.charge(1);
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let config = AgentConfig {
            system_prompt: None,
            depth: 1,
            tree: Some(tree.clone()),
            ..AgentConfig::default()
        };
        let mut lane =
            Agent::resume_from_store(client, ToolRegistry::new(), store, session, config).unwrap();
        let text = lane.run_turn("continue", |_| {}).await.unwrap();
        report.assert_async().await;
        assert_eq!(text, "what I found last time");
    }

    /// A lane whose tree wallet runs dry is not cut off mid-thought: it gets
    /// exactly one more call, with no tools, to report what it has. The
    /// wallet admits that call over its limit and counts it.
    #[tokio::test]
    async fn a_spent_lane_gets_one_tool_free_call_to_report() {
        let mut server = mockito::Server::new_async().await;
        let work = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_snap_call())
            .expect(1)
            .create_async()
            .await;
        let report = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::AllOf(vec![
                mockito::Matcher::Regex("shared budget of 1 tokens".into()),
                mockito::Matcher::Regex("Tools are no longer available".into()),
            ]))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(crate::test_support::sse_prose(
                "findings so far: two of three files read",
            ))
            .expect(1)
            .create_async()
            .await;
        let tree = Arc::new(crate::TreeBudget::new(crate::TreeLimits {
            max_tokens: 1,
            ..Default::default()
        }));
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let config = AgentConfig {
            system_prompt: None,
            depth: 1,
            tree: Some(tree.clone()),
            ..AgentConfig::default()
        };
        let mut lane = Agent::new(client, ToolRegistry::new(), store, session, config).unwrap();
        let text = lane.run_turn("go", |_| {}).await.unwrap();
        work.assert_async().await;
        report.assert_async().await;
        assert_eq!(text, "findings so far: two of three files read");
        assert!(lane.stopped_by_budget());
        assert_eq!(lane.turn_stop(), Some(crate::TurnStop::TreeBudget));
        assert_eq!(tree.usage().requests, 2, "the report call is counted");
        // Nothing more: a spent lane does not go around again.
        assert!(tree.exhausted(lane.session_id()).is_some());
    }

    /// A rule that fires on `.unwrap()` anywhere in the reply.
    fn no_unwrap_rule(interrupt: bool) -> crate::rules::RuleSet {
        crate::rules::RuleSet::new(vec![crate::rules::Rule {
            name: "no-unwrap".into(),
            pattern: regex::Regex::new(r"\.unwrap\(\)").unwrap(),
            scopes: vec![crate::rules::Scope::Text],
            message: "This project forbids `.unwrap()` — return a Result.".into(),
            interrupt,
            repeat: crate::rules::Repeat::Once,
        }])
    }

    #[tokio::test]
    async fn an_interrupting_rule_discards_the_reply_and_corrects_the_model() {
        let mut server = mockito::Server::new_async().await;
        // First call writes the forbidden thing; the retry (carrying the
        // reminder) answers properly.
        let offending = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("here you go: let x = thing.unwrap();"))
            .expect(1)
            .create_async()
            .await;
        let corrected = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("system-reminder".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("let x = thing?;"))
            .expect(1)
            .create_async()
            .await;

        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let mut agent = Agent::new(
            client,
            ToolRegistry::new(),
            store,
            session,
            AgentConfig {
                system_prompt: None,
                ..AgentConfig::default()
            },
        )
        .unwrap();
        agent.set_rules(no_unwrap_rule(true));

        let mut streamed = String::new();
        let out = agent
            .run_turn("write it", |event| {
                if let AgentEvent::Token(token) = event {
                    streamed.push_str(token);
                }
            })
            .await
            .unwrap();

        assert_eq!(out, "let x = thing?;");
        assert_eq!(
            streamed, "let x = thing?;",
            "rejected output must never reach the live stream"
        );
        // The offending reply never reached the transcript — that is the whole
        // point of interrupting rather than reminding afterwards.
        let text: String = agent
            .messages()
            .iter()
            .filter_map(|m| m.content_text())
            .collect();
        assert!(!text.contains("unwrap()"), "the bad reply was kept: {text}");
        offending.assert_async().await;
        corrected.assert_async().await;
    }

    #[tokio::test]
    async fn a_non_interrupting_rule_replies_again_with_its_reminder() {
        let mut server = mockito::Server::new_async().await;
        let noted = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("STYLE-TURN".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("TODO: tighten this later"))
            .expect(1)
            .create_async()
            .await;
        let corrected = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("system-reminder".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("Tightened now."))
            .expect(1)
            .create_async()
            .await;

        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let mut agent = Agent::new(
            client,
            ToolRegistry::new(),
            store,
            session,
            AgentConfig {
                system_prompt: None,
                ..AgentConfig::default()
            },
        )
        .unwrap();
        agent.set_rules(crate::rules::RuleSet::new(vec![crate::rules::Rule {
            name: "finish-todos".into(),
            pattern: regex::Regex::new("TODO").unwrap(),
            scopes: vec![crate::rules::Scope::Text],
            message: "Finish the work now instead of leaving a TODO.".into(),
            interrupt: false,
            repeat: crate::rules::Repeat::Once,
        }]));

        let out = agent.run_turn("STYLE-TURN", |_| {}).await.unwrap();

        assert_eq!(out, "Tightened now.");
        noted.assert_async().await;
        corrected.assert_async().await;
    }

    #[tokio::test]
    async fn a_non_interrupting_tool_rule_survives_tool_execution() {
        let mut server = mockito::Server::new_async().await;
        let tool_call = serde_json::json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "content": "",
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_missing",
                        "function": {
                            "name": "missing_tool",
                            "arguments": "{\"path\":\"forbidden/output\"}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        });
        let called = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("TOOL-RULE-TURN".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(format!("data: {tool_call}\n\ndata: [DONE]\n\n"))
            .expect(1)
            .create_async()
            .await;
        let reminded = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("system-reminder".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("Used the permitted path instead."))
            .expect(1)
            .create_async()
            .await;

        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let mut agent = Agent::new(
            client,
            ToolRegistry::new(),
            store,
            session,
            AgentConfig {
                system_prompt: None,
                ..AgentConfig::default()
            },
        )
        .unwrap();
        agent.set_rules(crate::rules::RuleSet::new(vec![crate::rules::Rule {
            name: "scoped-output".into(),
            pattern: regex::Regex::new("forbidden/").unwrap(),
            scopes: vec![crate::rules::Scope::ToolArguments],
            message: "Choose a permitted output path.".into(),
            interrupt: false,
            repeat: crate::rules::Repeat::Once,
        }]));

        let out = agent.run_turn("TOOL-RULE-TURN", |_| {}).await.unwrap();

        assert_eq!(out, "Used the permitted path instead.");
        called.assert_async().await;
        reminded.assert_async().await;
    }

    #[tokio::test]
    async fn a_spent_once_rule_cannot_cancel_a_later_matching_reply() {
        fn split_reply(first: &str, second: &str) -> String {
            let first = serde_json::json!({
                "choices": [{ "index": 0, "delta": { "content": first } }]
            });
            let second = serde_json::json!({
                "choices": [{
                    "index": 0,
                    "delta": { "content": second },
                    "finish_reason": "stop"
                }]
            });
            format!("data: {first}\n\ndata: {second}\n\ndata: [DONE]\n\n")
        }

        let mut server = mockito::Server::new_async().await;
        let first = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("FIRST-RULE-TURN".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(split_reply("thing.unwrap()", " rejected tail"))
            .expect(1)
            .create_async()
            .await;
        let correction = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("system-reminder".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("used ? instead"))
            .expect(1)
            .create_async()
            .await;
        let later = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("SECOND-RULE-TURN".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(split_reply(
                "mentioning thing.unwrap()",
                " must keep this suffix",
            ))
            .expect(1)
            .create_async()
            .await;

        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let mut agent = Agent::new(
            client,
            ToolRegistry::new(),
            store,
            session,
            AgentConfig {
                system_prompt: None,
                ..AgentConfig::default()
            },
        )
        .unwrap();
        agent.set_rules(no_unwrap_rule(true));

        assert_eq!(
            agent.run_turn("FIRST-RULE-TURN", |_| {}).await.unwrap(),
            "used ? instead"
        );
        assert_eq!(
            agent.run_turn("SECOND-RULE-TURN", |_| {}).await.unwrap(),
            "mentioning thing.unwrap() must keep this suffix"
        );
        first.assert_async().await;
        correction.assert_async().await;
        later.assert_async().await;
    }

    #[tokio::test]
    async fn once_rule_history_survives_a_cold_resume() {
        fn split_reply() -> String {
            let first = serde_json::json!({
                "choices": [{
                    "index": 0,
                    "delta": { "content": "mentioning thing.unwrap()" }
                }]
            });
            let second = serde_json::json!({
                "choices": [{
                    "index": 0,
                    "delta": { "content": " after resume" },
                    "finish_reason": "stop"
                }]
            });
            format!("data: {first}\n\ndata: {second}\n\ndata: [DONE]\n\n")
        }

        let mut server = mockito::Server::new_async().await;
        let first = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("BEFORE-RESUME".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("thing.unwrap()"))
            .expect(1)
            .create_async()
            .await;
        let correction = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("system-reminder".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("used ? instead"))
            .expect(1)
            .create_async()
            .await;
        let resumed = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("AFTER-RESUME".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(split_reply())
            .expect(1)
            .create_async()
            .await;

        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let config = AgentConfig {
            system_prompt: None,
            ..AgentConfig::default()
        };
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let mut agent = Agent::new(
            client.clone(),
            ToolRegistry::new(),
            store.clone(),
            session.clone(),
            config.clone(),
        )
        .unwrap();
        agent.set_rules(no_unwrap_rule(true));
        assert_eq!(
            agent.run_turn("BEFORE-RESUME", |_| {}).await.unwrap(),
            "used ? instead"
        );
        drop(agent);

        let mut resumed_agent =
            Agent::resume_from_store(client, ToolRegistry::new(), store, session, config).unwrap();
        resumed_agent.set_rules(no_unwrap_rule(true));

        assert_eq!(
            resumed_agent
                .run_turn("AFTER-RESUME", |_| {})
                .await
                .unwrap(),
            "mentioning thing.unwrap() after resume"
        );
        first.assert_async().await;
        correction.assert_async().await;
        resumed.assert_async().await;
    }

    #[tokio::test]
    async fn a_rule_that_never_matches_costs_nothing() {
        let mut server = mockito::Server::new_async().await;
        let once = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("all good here"))
            .expect(1)
            .create_async()
            .await;

        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let mut agent = Agent::new(
            client,
            ToolRegistry::new(),
            store,
            session,
            AgentConfig {
                system_prompt: None,
                ..AgentConfig::default()
            },
        )
        .unwrap();
        agent.set_rules(no_unwrap_rule(true));

        assert_eq!(agent.run_turn("hi", |_| {}).await.unwrap(), "all good here");
        once.assert_async().await;
    }

    #[tokio::test]
    async fn run_turn_stops_immediately_when_cancelled() {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        // Point at an unroutable address: if cancellation didn't short-circuit
        // before the network call, the turn would hang/err on connect instead of
        // returning cleanly.
        let client = OxenClient::new("http://127.0.0.1:1/api/ai", "key", "claude-opus-4-8");
        let config = AgentConfig {
            system_prompt: None,
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(client, ToolRegistry::new(), store, session, config).unwrap();

        // Pre-cancel the turn's stop signal; the loop bails before any request.
        let token = CancellationToken::new();
        token.cancel();
        agent.set_cancel_token(token);

        let out = agent.run_turn("do a lot of work", |_| {}).await.unwrap();
        assert_eq!(out, "");
        // Only the user message was persisted — no assistant reply for a turn that
        // never reached the model.
        assert_eq!(agent.messages().last().unwrap().role, "user");
    }

    #[tokio::test]
    async fn continue_turn_retries_without_duplicating_the_user_message() {
        // A failed turn leaves its user message in the transcript; retrying via
        // continue_turn (after e.g. authenticating past a 401) must not re-add it.
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");

        // First attempt: an unroutable endpoint makes the model call fail after
        // the user message is pushed — exactly the shape of a 401 mid-turn.
        let dead = OxenClient::new("http://127.0.0.1:1/api/ai", "key", "claude-opus-4-8");
        let config = AgentConfig {
            system_prompt: None,
            context_window: Some(128_000),
            // A refused connection is transient; backing off on it is the
            // retry tests' business, not this one's.
            retry: crate::test_support::fast_retry(1),
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(dead, ToolRegistry::new(), store, session, config).unwrap();

        agent
            .run_turn("Write me a README", |_| {})
            .await
            .expect_err("the first attempt should fail to reach the model");
        assert_eq!(
            agent.messages().iter().filter(|m| m.role == "user").count(),
            1,
            "the failed turn should have recorded exactly one user message"
        );

        // Now the key is set: swap in a working client and continue the turn.
        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("done"))
            .create_async()
            .await;
        agent.set_client(OxenClient::new(server.url(), "key", "claude-opus-4-8"));

        let out = agent.continue_turn(|_| {}).await.unwrap();
        assert_eq!(out, "done");
        // Still exactly one user message (not duplicated), now followed by the reply.
        assert_eq!(
            agent.messages().iter().filter(|m| m.role == "user").count(),
            1,
            "the retry must not append a second copy of the user prompt"
        );
        assert_eq!(agent.messages().last().unwrap().role, "assistant");
    }

    #[tokio::test]
    async fn a_result_that_lands_after_the_turn_ended_is_delivered_by_its_own_turn() {
        let mut server = mockito::Server::new_async().await;
        let replies = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("Here's your video."))
            .expect(2)
            .create_async()
            .await;
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let config = AgentConfig {
            system_prompt: None,
            context_window: Some(128_000),
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(client, ToolRegistry::new(), store, session, config).unwrap();

        // Nothing pending: no turn, no model call.
        assert_eq!(agent.deliver_pending(|_| {}).await.unwrap(), None);

        agent.run_turn("Make me a video", |_| {}).await.unwrap();
        agent.tools.asides().push(harness_tools::Aside {
            kind: "media".into(),
            title: "video generation finished: 1/1 ready (robot)".into(),
            body: "generations/robot.mp4".into(),
        });
        assert!(agent.has_pending_deliveries().await);

        let reply = agent.deliver_pending(|_| {}).await.unwrap();
        assert_eq!(reply.as_deref(), Some("Here's your video."));
        assert!(!agent.has_pending_deliveries().await);
        let delivery = &agent.messages()[agent.messages().len() - 2];
        assert!(
            delivery
                .content_text()
                .unwrap_or_default()
                .contains("generations/robot.mp4"),
            "the result reaches the model: {delivery:?}"
        );
        assert_eq!(agent.deliver_pending(|_| {}).await.unwrap(), None);
        replies.assert_async().await;
    }

    /// SSE for a reply whose `write_file` call was cut off at the response
    /// token limit: unterminated arguments JSON, `finish_reason: "length"`.
    fn sse_truncated_tool_call() -> String {
        let chunk = serde_json::json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_1",
                        "function": {
                            "name": "write_file",
                            "arguments": "{\"path\":\"index.html\",\"contents\":\"<!doctype h"
                        }
                    }]
                },
                "finish_reason": "length"
            }]
        });
        format!("data: {chunk}\n\ndata: [DONE]\n\n")
    }

    #[tokio::test]
    async fn a_tool_call_truncated_at_the_output_limit_gets_a_targeted_error() {
        let mut server = mockito::Server::new_async().await;
        // Bottom-up: the base reply is the truncated call; the follow-up
        // carrying its tool result must see the split-the-work error, not a
        // bare JSON parse failure.
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_truncated_tool_call())
            .create_async()
            .await;
        let recovery = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("output-token limit".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("The write was too large and needs splitting."))
            .expect(1)
            .create_async()
            .await;

        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let config = AgentConfig {
            system_prompt: None,
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(client, ToolRegistry::new(), store, session, config).unwrap();

        let out = agent.run_turn("build the page", |_| {}).await.unwrap();
        assert_eq!(out, "The write was too large and needs splitting.");
        recovery.assert_async().await;
    }

    /// SSE for a reply that calls `update_plan` with a single item in `status`,
    /// alongside a bit of prose.
    fn sse_plan_update(status: &str) -> String {
        let plan_args = serde_json::json!({
            "plan": [{ "content": "Research", "active_form": "Researching", "status": status }]
        })
        .to_string();
        let chunk = serde_json::json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "content": "Working on it.",
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_1",
                        "function": { "name": "update_plan", "arguments": plan_args }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        });
        format!("data: {chunk}\n\ndata: [DONE]\n\n")
    }

    fn plan_test_agent(url: String, store: Arc<HistoryStore>) -> Agent {
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(url, "key", "claude-opus-4-8");
        let mut tools = ToolRegistry::new();
        tools.register_typed(harness_tools::PlanTool::new());
        let config = AgentConfig {
            system_prompt: None,
            ..AgentConfig::default()
        };
        Agent::new(client, tools, store, session, config).unwrap()
    }

    #[tokio::test]
    async fn plan_stall_nudge_fires_when_a_turn_abandons_an_open_plan() {
        let mut server = mockito::Server::new_async().await;
        // Mockito serves the most recently defined matching mock, so these read
        // bottom-up: the base reply lays out an open plan; a request carrying
        // the recorded plan result gets the stall (prose, plan unfinished); a
        // request carrying the nudge gets the recovery.
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_plan_update("in_progress"))
            .create_async()
            .await;
        server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("0/1 done".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose(
                "The search failed, so that is where things stand.",
            ))
            .create_async()
            .await;
        let recovery = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("unfinished items".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("Recovered: reconciled the plan."))
            .expect(1)
            .create_async()
            .await;

        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let mut agent = plan_test_agent(server.url(), store);

        let out = agent.run_turn("research this topic", |_| {}).await.unwrap();
        assert_eq!(out, "Recovered: reconciled the plan.");
        recovery.assert_async().await;

        // The nudge is a request-only corrective — never persisted to the
        // transcript, and the user's single message stays the only user turn.
        assert!(agent.messages().iter().all(|m| !m
            .content_text()
            .unwrap_or_default()
            .contains("unfinished items")));
        assert_eq!(
            agent.messages().iter().filter(|m| m.role == "user").count(),
            1
        );
    }

    #[tokio::test]
    async fn no_plan_stall_nudge_when_the_plan_is_complete() {
        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_plan_update("completed"))
            .create_async()
            .await;
        server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("1/1 done".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("All done."))
            .create_async()
            .await;
        let nudge = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("unfinished items".into()))
            .expect(0)
            .create_async()
            .await;

        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let mut agent = plan_test_agent(server.url(), store);

        let out = agent.run_turn("research this topic", |_| {}).await.unwrap();
        assert_eq!(out, "All done.");
        nudge.assert_async().await;
    }

    #[tokio::test]
    async fn a_tool_learns_which_session_turn_and_call_asked() {
        use harness_tools::CallContext;

        /// Keeps every context it was run with.
        struct WhoAskedTool(Arc<std::sync::Mutex<Vec<CallContext>>>);
        #[derive(serde::Deserialize, schemars::JsonSchema)]
        struct WhoAskedArgs {}
        #[async_trait::async_trait]
        impl harness_tools::TypedTool for WhoAskedTool {
            const NAME: &'static str = "who_asked";
            type Args = WhoAskedArgs;
            fn description(&self) -> &str {
                "say who asked"
            }
            async fn run(
                &self,
                _: WhoAskedArgs,
                call: &CallContext,
            ) -> Result<String, harness_tools::ToolError> {
                self.0.lock().unwrap().push(call.clone());
                Ok("noted".into())
            }
        }

        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(crate::test_support::sse_tool_call(
                "call_42",
                "who_asked",
                serde_json::json!({}),
            ))
            .create_async()
            .await;
        server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("noted".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("done"))
            .create_async()
            .await;

        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut tools = ToolRegistry::new();
        tools.register_typed(WhoAskedTool(seen.clone()));
        let config = AgentConfig {
            system_prompt: None,
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(client, tools, store.clone(), session.clone(), config).unwrap();

        let out = agent.run_turn("who am I", |_| {}).await.unwrap();
        assert_eq!(out, "done");

        // The turn is addressed by the user message that started it — the
        // same seq a rewind would go back to.
        let (turn_seq, _) = store.user_turns(&session).unwrap().pop().unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen.as_slice(),
            &[CallContext::new(session.clone(), Some(turn_seq), "call_42")]
        );
    }

    #[tokio::test]
    async fn image_marker_in_a_tool_result_attaches_the_image() {
        // A tool that "captures" an image file and marks it in its result.
        struct SnapTool(std::path::PathBuf);
        #[derive(serde::Deserialize, schemars::JsonSchema)]
        struct SnapArgs {}
        #[async_trait::async_trait]
        impl harness_tools::TypedTool for SnapTool {
            const NAME: &'static str = "snap";
            type Args = SnapArgs;
            fn description(&self) -> &str {
                "take a snapshot"
            }
            async fn run(
                &self,
                _: SnapArgs,
                _call: &harness_tools::CallContext,
            ) -> Result<String, harness_tools::ToolError> {
                // A minimal 1x1 PNG so attachment classification sees an image.
                const PNG: &[u8] = &[
                    0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D',
                    b'R', 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1f, 0x15, 0xc4, 0x89,
                ];
                std::fs::write(&self.0, PNG).unwrap();
                Ok(format!(
                    "Captured the preview. {}",
                    harness_core::attach::image_marker(&self.0.display().to_string())
                ))
            }
        }

        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_snap_call())
            .create_async()
            .await;
        // The follow-up call (the one carrying the image) ends the turn.
        server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("image attached below".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("looks good"))
            .create_async()
            .await;

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let mut tools = ToolRegistry::new();
        tools.register_typed(SnapTool(dir.path().join("shot.png")));
        let config = AgentConfig {
            system_prompt: None,
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(client, tools, store, session, config).unwrap();

        let out = agent.run_turn("check the preview", |_| {}).await.unwrap();
        assert_eq!(out, "looks good");

        // The tool result the model reads has the marker replaced…
        let tool_msg = agent
            .messages()
            .iter()
            .find(|m| m.role == "tool")
            .and_then(ChatMessage::content_text)
            .unwrap();
        assert!(tool_msg.contains("(image attached below)"), "{tool_msg}");
        assert!(!tool_msg.contains("<<attach-image:"), "{tool_msg}");
        // …and the image follows as a multimodal user message (text + image).
        let image_msg = agent
            .messages()
            .iter()
            .rev()
            .find(|m| m.role == "user")
            .unwrap();
        match &image_msg.content {
            Some(harness_llm::types::MessageContent::Parts(parts)) => {
                assert_eq!(parts.len(), 2, "text part + image part");
            }
            other => panic!("expected multimodal user message, got {other:?}"),
        }
    }

    /// Two image-producing calls in one reply: both results come first, then
    /// the images. Interleaving them (result, image, result, image) made the
    /// provider reject the transcript — the second call had no result
    /// "immediately after" the reply.
    #[tokio::test]
    async fn images_from_parallel_calls_follow_all_of_the_rounds_results() {
        struct SnapTool(std::path::PathBuf);
        #[derive(serde::Deserialize, schemars::JsonSchema)]
        struct SnapArgs {}
        #[async_trait::async_trait]
        impl harness_tools::TypedTool for SnapTool {
            const NAME: &'static str = "snap";
            type Args = SnapArgs;
            fn description(&self) -> &str {
                "take a snapshot"
            }
            async fn run(
                &self,
                _: SnapArgs,
                _call: &harness_tools::CallContext,
            ) -> Result<String, harness_tools::ToolError> {
                const PNG: &[u8] = &[
                    0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D',
                    b'R', 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1f, 0x15, 0xc4, 0x89,
                ];
                std::fs::write(&self.0, PNG).unwrap();
                Ok(format!(
                    "Captured. {}",
                    harness_core::attach::image_marker(&self.0.display().to_string())
                ))
            }
        }

        let two_calls = serde_json::json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "content": "",
                    "tool_calls": [
                        {"index": 0, "id": "snap_a", "function": {"name": "snap", "arguments": "{}"}},
                        {"index": 1, "id": "snap_b", "function": {"name": "snap", "arguments": "{}"}}
                    ]
                },
                "finish_reason": "tool_calls"
            }]
        });
        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(format!("data: {two_calls}\n\ndata: [DONE]\n\n"))
            .create_async()
            .await;
        server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("image attached below".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("both look good"))
            .create_async()
            .await;

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let mut tools = ToolRegistry::new();
        tools.register_typed(SnapTool(dir.path().join("shot.png")));
        let config = AgentConfig {
            system_prompt: None,
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(client, tools, store, session, config).unwrap();

        let out = agent.run_turn("compare two shots", |_| {}).await.unwrap();
        assert_eq!(out, "both look good");

        let shape: Vec<(&str, Option<&str>)> = agent
            .messages()
            .iter()
            .map(|m| (m.role.as_str(), m.tool_call_id.as_deref()))
            .collect();
        assert_eq!(
            shape,
            vec![
                ("user", None),
                ("assistant", None),
                ("tool", Some("snap_a")),
                ("tool", Some("snap_b")),
                ("user", None),
                ("user", None),
                ("assistant", None),
            ]
        );
    }

    #[tokio::test]
    async fn an_interjection_sent_during_the_final_reply_forces_another_round() {
        let mut server = mockito::Server::new_async().await;
        // The follow-up round is the request that carries the interjection;
        // define it first so body matching routes it here.
        let followup = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("also check the tests".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("addressed the steering"))
            .expect(1)
            .create_async()
            .await;
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("first answer"))
            .expect(1)
            .create_async()
            .await;

        let mut agent = retry_test_agent(server.url(), fast_retry(2));
        let handle = agent.interjections();

        // Push from the event callback — i.e. while the first reply is
        // streaming, exactly when a real user would be typing.
        let pushed = std::cell::Cell::new(false);
        // What the host saw, in order: the delivery is announced after the
        // first reply's tokens and before the second's.
        let seen = std::cell::RefCell::new(Vec::new());
        let out = agent
            .run_turn("hello", |e| {
                match e {
                    AgentEvent::Token(t) => seen.borrow_mut().push(format!("token:{t}")),
                    AgentEvent::Interjected { text } => {
                        seen.borrow_mut().push(format!("interjected:{text}"))
                    }
                    _ => {}
                }
                if matches!(e, AgentEvent::Token(_)) && !pushed.get() {
                    pushed.set(true);
                    handle.push("wait — also check the tests");
                }
            })
            .await
            .unwrap();
        let seen = seen.into_inner();
        let delivered = seen
            .iter()
            .position(|s| s == "interjected:wait — also check the tests")
            .expect("the delivery should be announced");
        assert!(seen[..delivered].concat().contains("first answer"));
        assert!(seen[delivered..]
            .concat()
            .contains("addressed the steering"));

        // The turn did not end on "first answer": the interjection forced a
        // second round whose reply is the final one.
        assert_eq!(out, "addressed the steering");
        // The transcript carries the user's clean text — no framing wrapper
        // (the store is verbatim history: renderers and exports read it back).
        let stored = agent
            .messages()
            .iter()
            .find(|m| {
                m.role == "user"
                    && m.content_text()
                        .is_some_and(|t| t.contains("also check the tests"))
            })
            .expect("the interjection should be in the transcript");
        assert_eq!(
            stored.content_text().as_deref(),
            Some("wait — also check the tests")
        );
        followup.assert_async().await;
    }

    #[tokio::test]
    async fn interjections_pending_at_turn_start_land_before_the_first_model_call() {
        let mut server = mockito::Server::new_async().await;
        // One call total: both the prompt and the interjection are in it.
        let only = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex(
                "left over from the last turn".into(),
            ))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("done"))
            .expect(1)
            .create_async()
            .await;

        let mut agent = retry_test_agent(server.url(), fast_retry(2));
        agent.interjections().push("left over from the last turn");

        let out = agent.run_turn("hello", |_| {}).await.unwrap();
        assert_eq!(out, "done");
        only.assert_async().await;
        // FIFO in the transcript: prompt first, then the framed interjection.
        let users: Vec<String> = agent
            .messages()
            .iter()
            .filter(|m| m.role == "user")
            .filter_map(|m| m.content_text())
            .collect();
        assert_eq!(users.len(), 2);
        assert_eq!(users[0], "hello");
        assert_eq!(users[1], "left over from the last turn");
    }

    #[tokio::test]
    async fn an_empty_reply_is_resampled_instead_of_ending_the_turn_silently() {
        let mut server = mockito::Server::new_async().await;
        // First call: the stream completes cleanly but carries no content and
        // no tool calls — a degenerate generation. The turn must ask again.
        let empty = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose(""))
            .expect(1)
            .create_async()
            .await;
        let good = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("recovered"))
            .expect(1)
            .create_async()
            .await;

        let mut agent = retry_test_agent(server.url(), fast_retry(2));
        let out = agent.run_turn("hello", |_| {}).await.unwrap();

        assert_eq!(out, "recovered");
        // The degenerate round left nothing behind: exactly one assistant
        // message, the real one.
        let assistant_count = agent
            .messages()
            .iter()
            .filter(|m| m.role == "assistant")
            .count();
        assert_eq!(assistant_count, 1);
        empty.assert_async().await;
        good.assert_async().await;
    }

    #[tokio::test]
    async fn gemini_generation_failure_gets_one_corrective_on_either_transport() {
        for status in [200, 502] {
            let mut server = mockito::Server::new_async().await;
            let failure = serde_json::json!({"error": {
                "type": "model_response_error", "code": 502,
                "detail": "Gemini generation failed: MALFORMED_FUNCTION_CALL"
            }});
            let body = if status == 200 {
                format!("data: {failure}\n\ndata: [DONE]\n\n")
            } else {
                failure.to_string()
            };
            let failed = server
                .mock("POST", "/chat/completions")
                .with_status(status)
                .with_body(body)
                .expect(1)
                .create_async()
                .await;
            let corrected = server
                .mock("POST", "/chat/completions")
                .match_body(mockito::Matcher::Regex("one valid tool call".into()))
                .with_body(sse_prose("recovered"))
                .expect(1)
                .create_async()
                .await;
            let mut agent = retry_test_agent(server.url(), fast_retry(4));
            let mut nudges = Vec::new();
            let answer = agent
                .run_turn("finish", |event| match event {
                    AgentEvent::Nudged { reason } => nudges.push(reason.clone()),
                    AgentEvent::Retrying { .. } => {
                        panic!("generation failure took the network retry path")
                    }
                    _ => {}
                })
                .await
                .unwrap();
            assert_eq!(answer, "recovered");
            assert_eq!(nudges.len(), 1);
            assert!(nudges[0].contains("MALFORMED_FUNCTION_CALL"));
            assert_eq!(
                agent.messages().iter().filter(|m| m.role == "user").count(),
                1
            );
            failed.assert_async().await;
            corrected.assert_async().await;
        }
    }

    #[tokio::test]
    async fn gemini_generation_failure_preserves_the_reason_and_bounds_work() {
        for (reason, requests) in [
            ("EMPTY_RESPONSE", 2),
            ("MALFORMED_RESPONSE", 2),
            ("MISSING_THOUGHT_SIGNATURE", 1),
        ] {
            let mut server = mockito::Server::new_async().await;
            let body = serde_json::json!({"error": {"detail": format!("Gemini generation failed: {reason}")}});
            let mock = server
                .mock("POST", "/chat/completions")
                .with_status(502)
                .with_body(body.to_string())
                .expect(requests)
                .create_async()
                .await;
            let mut agent = retry_test_agent(server.url(), fast_retry(4));
            let err = agent.run_turn("finish", |_| {}).await.unwrap_err();
            assert!(err.to_string().contains(reason), "{err}");
            assert!(agent.messages().iter().all(|m| m.role != "assistant"));
            mock.assert_async().await;
        }
    }

    #[tokio::test]
    async fn deepseek_tool_continuation_is_wire_only_and_dies_with_the_turn() {
        let mut server = mockito::Server::new_async().await;
        let first = server.mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("start".into()))
            .with_body(format!("data: {{\"choices\":[{{\"delta\":{{\"reasoning_content\":\"private-marker\"}}}}]}}\n\n{}",
                crate::test_support::sse_tool_call("call-1","snap",serde_json::json!({}))))
            .expect(1).create_async().await;
        let second = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex(
                r#""reasoning_content":"private-marker""#.into(),
            ))
            .with_body(sse_prose("finished"))
            .expect(1)
            .create_async()
            .await;
        let last = server
            .mock("POST", "/chat/completions")
            .match_request(|request| {
                let body = request.utf8_lossy_body().unwrap();
                body.contains("followup") && !body.contains("private-marker")
            })
            .with_body(sse_prose("done"))
            .expect(1)
            .create_async()
            .await;
        let mut agent = retry_test_agent(server.url(), fast_retry(1));
        agent.config.model = "deepseek-v4-1-flash".into();
        let log = tempfile::NamedTempFile::new().unwrap();
        agent.config.request_log = Some(log.path().to_path_buf());
        assert_eq!(agent.run_turn("start", |_| {}).await.unwrap(), "finished");
        assert_eq!(agent.run_turn("followup", |_| {}).await.unwrap(), "done");
        for mock in [first, second, last] {
            mock.assert_async().await;
        }
        let history = agent
            .usage_store()
            .messages_typed_after::<ChatMessage>(agent.session_id(), -1)
            .unwrap();
        assert!(!serde_json::to_string(&history)
            .unwrap()
            .contains("private-marker"));
        assert!(!std::fs::read_to_string(log.path())
            .unwrap()
            .contains("private-marker"));
    }

    #[tokio::test]
    async fn gemini_reasoning_only_stop_is_corrected_and_accounted_without_logging_text() {
        let mut server = mockito::Server::new_async().await;
        let log = tempfile::tempdir().unwrap();
        let path = log.path().join("requests.jsonl");
        let chunk = serde_json::json!({
            "choices":[{"delta":{"reasoning_content":"private thought","content":"  "},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":197389,"completion_tokens":8187,"completion_tokens_details":{"reasoning_tokens":8187}}
        });
        let failure = server
            .mock("POST", "/chat/completions")
            .with_body(format!("data: {chunk}\n\ndata: [DONE]\n\n"))
            .expect(1)
            .create_async()
            .await;
        let good = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("brief answer".into()))
            .with_body(sse_prose("finished"))
            .expect(1)
            .create_async()
            .await;
        let mut agent = retry_test_agent(server.url(), fast_retry(4));
        agent.config.max_output_tokens = Some(65_536);
        agent.config.context_window = Some(1_048_576);
        agent.config.request_log = Some(path.clone());
        let answer = agent.run_turn("finish", |_| {}).await.unwrap();
        assert_eq!(answer, "finished");
        let log = std::fs::read_to_string(path).unwrap();
        assert!(!log.contains("private thought"));
        let first: serde_json::Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
        assert_eq!(first["usage"]["completion_tokens"], 8187);
        assert_eq!(first["usage"]["reasoning_tokens"], 8187);
        assert_eq!(first["usage"]["non_reasoning_tokens"], 0);
        assert_eq!(first["saw_reasoning"], true);
        failure.assert_async().await;
        good.assert_async().await;
    }

    #[tokio::test]
    async fn a_filtered_reply_never_retries_or_runs_partial_tools() {
        let mut server = mockito::Server::new_async().await;
        let filtered = serde_json::json!({
            "choices": [{
                "delta": {"tool_calls": [{
                    "index": 0, "id": "call_snap",
                    "function": {"name": "snap", "arguments": "{\"private\":"}
                }]},
                "finish_reason": "content_filter"
            }]
        });
        let mock = server
            .mock("POST", "/chat/completions")
            .with_body(format!("data: {filtered}\n\ndata: [DONE]\n\n"))
            .expect(1)
            .create_async()
            .await;
        let mut agent = retry_test_agent(server.url(), fast_retry(4));
        let error = agent.run_turn("finish", |_| {}).await.unwrap_err();
        assert!(error.to_string().contains("content_filter"), "{error}");
        assert!(agent
            .messages()
            .iter()
            .all(|m| m.role != "assistant" && m.role != "tool"));
        mock.assert_async().await;
    }

    #[tokio::test]
    async fn empty_reply_resampling_is_bounded() {
        let mut server = mockito::Server::new_async().await;
        // After one corrected retry, another empty reply must end the turn.
        let empty = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose(""))
            .expect(2)
            .create_async()
            .await;

        let mut agent = retry_test_agent(server.url(), fast_retry(2));
        let err = agent.run_turn("hello", |_| {}).await.unwrap_err();

        // The user is told nothing came back, instead of a blank reply that
        // reads as a finished turn.
        assert!(
            matches!(
                err,
                AgentError::EmptyReply {
                    attempts: 2,
                    output_cap: None,
                    ..
                }
            ),
            "{err:?}"
        );
        assert!(err.to_string().contains("empty reply 2 times"), "{err}");
        // Nothing blank was left in the transcript for a resume to trip on.
        assert!(agent.messages().iter().all(|m| m.role != "assistant"));
        empty.assert_async().await;
    }

    /// SSE for a reply cut off mid tool call as the hub delivers it: the
    /// partial call is dropped, the finish reason still says `stop`, and
    /// only the usage shows the whole allowance was spent.
    fn sse_cut_off_at(completion_tokens: usize) -> String {
        let empty = serde_json::json!({
            "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }]
        });
        let usage = serde_json::json!({
            "choices": [],
            "usage": {
                "prompt_tokens": 100,
                "completion_tokens": completion_tokens,
                "total_tokens": 100 + completion_tokens
            }
        });
        format!("data: {empty}\n\ndata: {usage}\n\ndata: [DONE]\n\n")
    }

    #[tokio::test]
    async fn a_reply_cut_off_at_the_output_cap_is_retried_with_a_corrective() {
        let mut server = mockito::Server::new_async().await;
        let cap = AgentConfig::default().effective_response_reserve();
        let cut_off = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_cut_off_at(cap))
            .expect(1)
            .create_async()
            .await;
        // The second request must carry the corrective: re-sending the same
        // prompt would be cut off at the same place.
        let corrected = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("token output limit".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("wrote it in parts"))
            .expect(1)
            .create_async()
            .await;

        let mut agent = retry_test_agent(server.url(), fast_retry(2));
        let mut nudged = Vec::new();
        let out = agent
            .run_turn("build the page", |e| {
                if let AgentEvent::Nudged { reason } = e {
                    nudged.push(reason.clone());
                }
            })
            .await
            .unwrap();

        assert_eq!(out, "wrote it in parts");
        assert_eq!(nudged.len(), 1, "{nudged:?}");
        // The corrective is one-shot and never stored.
        assert!(agent.messages().iter().all(|m| !m
            .content_text()
            .is_some_and(|t| t.contains("token output limit"))));
        cut_off.assert_async().await;
        corrected.assert_async().await;
    }

    #[tokio::test]
    async fn replies_that_keep_hitting_the_output_cap_fail_the_turn_naming_the_limit() {
        let mut server = mockito::Server::new_async().await;
        let cap = AgentConfig::default().effective_response_reserve();
        let cut_off = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_cut_off_at(cap))
            .expect(3)
            .create_async()
            .await;

        let mut agent = retry_test_agent(server.url(), fast_retry(2));
        let err = agent.run_turn("build the page", |_| {}).await.unwrap_err();

        assert!(
            matches!(err, AgentError::EmptyReply { output_cap: Some(c), .. } if c == cap),
            "{err:?}"
        );
        let message = err.to_string();
        assert!(
            message.contains(&format!("{cap}-token output limit")),
            "{message}"
        );
        cut_off.assert_async().await;
    }

    #[tokio::test]
    async fn session_budget_stops_the_turn_before_the_model_is_called() {
        // An unroutable endpoint proves the stop happens before any network
        // call — the budget check refuses the request outright.
        let client = OxenClient::new("http://127.0.0.1:1/api/ai", "key", "claude-opus-4-8");
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let config = AgentConfig {
            system_prompt: None,
            budget: Some(crate::SessionBudget::new(1)),
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(client, ToolRegistry::new(), store, session, config).unwrap();

        let out = agent.run_turn("do something big", |_| {}).await.unwrap();
        assert!(out.contains("budget"), "should explain the stop: {out}");
        // The explanation is a normal assistant message, so the transcript
        // (and any resumed session) records why the turn ended.
        assert_eq!(agent.messages().last().unwrap().role, "assistant");
    }

    /// SSE for a reply that always makes the same `echo` tool call.
    fn sse_echo_call() -> String {
        let chunk = serde_json::json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "content": "",
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_echo",
                        "function": { "name": "echo", "arguments": "{}" }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        });
        format!("data: {chunk}\n\ndata: [DONE]\n\n")
    }

    #[tokio::test]
    async fn an_identical_tool_loop_is_nudged_then_stopped() {
        struct EchoTool;
        #[derive(serde::Deserialize, schemars::JsonSchema)]
        struct EchoArgs {}
        #[async_trait::async_trait]
        impl harness_tools::TypedTool for EchoTool {
            const NAME: &'static str = "echo";
            type Args = EchoArgs;
            fn description(&self) -> &str {
                "always returns the same thing"
            }
            async fn run(
                &self,
                _: EchoArgs,
                _call: &harness_tools::CallContext,
            ) -> Result<String, harness_tools::ToolError> {
                Ok("the same output".into())
            }
        }

        let mut server = mockito::Server::new_async().await;
        // The model is stuck: every request gets the identical tool call back.
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_echo_call())
            .create_async()
            .await;
        // The corrective nudge must appear in at least one request.
        let nudged = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("identical arguments".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_echo_call())
            .expect_at_least(1)
            .create_async()
            .await;

        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let mut tools = ToolRegistry::new();
        tools.register_typed(EchoTool);
        let config = AgentConfig {
            system_prompt: None,
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(client, tools, store, session, config).unwrap();

        let out = agent.run_turn("loop forever", |_| {}).await.unwrap();
        assert_eq!(agent.turn_stop(), Some(crate::TurnStop::ToolLoop));
        assert!(!agent.stopped_by_budget());
        assert!(
            out.contains("identical") && out.contains("echo"),
            "should stop with an explanation naming the tool: {out}"
        );
        nudged.assert_async().await;
        // Exactly STOP_AFTER identical executions happened — not an unbounded spin.
        let tool_results = agent.messages().iter().filter(|m| m.role == "tool").count();
        assert_eq!(tool_results as u32, crate::loopguard::STOP_AFTER);
    }

    /// Reasoning the server refused never reached the model, so its weight
    /// must not teach the agent that ordinary text costs fewer tokens.
    #[tokio::test]
    async fn refused_reasoning_is_left_out_of_the_token_accounting() {
        let mut server = mockito::Server::new_async().await;
        let replays = |r: &mockito::Request| {
            let body = r.utf8_lossy_body().unwrap();
            body.contains("reasoning_content")
        };
        server
            .mock("POST", "/chat/completions")
            .match_request(replays)
            .with_status(400)
            .with_body(r#"{"error":{"message":"'reasoning_content' is unsupported"}}"#)
            .create_async()
            .await;
        server
            .mock("POST", "/chat/completions")
            .match_request(move |r| !replays(r))
            .with_body(sse_prose("done"))
            .create_async()
            .await;
        let mut agent = retry_test_agent(server.url(), fast_retry(1));
        let author = agent.config.model.clone();
        agent
            .push(ChatMessage {
                reasoning: Some(harness_llm::types::Reasoning {
                    author,
                    field: harness_llm::types::ReasoningField::ReasoningContent,
                    text: "r".repeat(40_000),
                }),
                ..ChatMessage::assistant("earlier")
            })
            .unwrap();

        agent.run_turn("go on", |_| {}).await.unwrap();

        // No usage came back, so the estimate is what gets charged.
        assert!(
            agent.prompt_tokens_used < 10_000,
            "charged {} tokens",
            agent.prompt_tokens_used
        );
    }

    /// The server finishes the reply only once the thinking has been shown.
    /// A rule that also held the thinking back would run this into the time limit.
    #[tokio::test]
    async fn thinking_is_shown_while_a_rule_holds_the_reply_back() {
        let (shown, seen) = std::sync::mpsc::channel();
        let seen = std::sync::Mutex::new(seen);
        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_chunked_body(move |body| {
                body.write_all(
                    b"data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"hmm, oxen\"}}]}\n\n",
                )?;
                let limit = std::time::Duration::from_secs(2);
                let live = seen.lock().unwrap().recv_timeout(limit).is_ok();
                let reply = if live { "Two." } else { "held back" };
                body.write_all(sse_prose(reply).as_bytes())
            })
            .create_async()
            .await;
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let config = AgentConfig {
            system_prompt: None,
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(client, ToolRegistry::new(), store, session, config).unwrap();
        agent.set_rules(no_unwrap_rule(true));
        let mut thinking = String::new();
        let text = agent
            .run_turn("how many?", |event| {
                if let AgentEvent::Reasoning(t) = event {
                    thinking.push_str(t);
                    let _ = shown.send(());
                }
            })
            .await
            .unwrap();
        assert_eq!(thinking, "hmm, oxen\n");
        assert_eq!(text, "Two.", "the thinking waited for the reply");
    }

    #[tokio::test]
    async fn thoughts_stay_apart_while_a_rule_holds_the_reply_between_them() {
        let delta = |field: &str, text: &str| {
            let chunk =
                serde_json::json!({ "choices": [{ "index": 0, "delta": { field: text } }] });
            format!("data: {chunk}\n\n")
        };
        let body = [
            delta("reasoning_content", "Count the "),
            delta("reasoning_content", "oxen."),
            delta("content", "Two, "),
            delta("reasoning_content", "Check again."),
            sse_prose("still two."),
        ];
        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(body.concat())
            .create_async()
            .await;
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let config = AgentConfig {
            system_prompt: None,
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(client, ToolRegistry::new(), store, session, config).unwrap();
        agent.set_rules(no_unwrap_rule(true));
        let mut thinking = String::new();
        let text = agent
            .run_turn("how many?", |event| {
                if let AgentEvent::Reasoning(t) = event {
                    thinking.push_str(t);
                }
            })
            .await
            .unwrap();
        assert_eq!(thinking, "Count the oxen.\nCheck again.\n");
        assert_eq!(text, "Two, still two.");
    }
}
