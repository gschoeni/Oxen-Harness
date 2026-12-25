//! Keeping the transcript inside the context window.
//!
//! Two stages, and one speculation. [`Agent::fit_context`] is the gate every
//! model call passes through: if the transcript still fits, it returns; if it
//! doesn't, [`Agent::compact_to_fit`] prunes stale tool output and then
//! summarizes the oldest turns. Because that summary is itself a model call
//! made at the worst possible moment — mid-turn, with the user waiting — one
//! is started speculatively as the budget nears ([`Agent::maybe_prefire`]) and
//! spliced in when the line is actually crossed ([`Agent::consume_prefire`]).
//!
//! Only the in-memory transcript is touched; the history store keeps the full
//! record, so nothing the user said is ever lost to compaction.

use harness_llm::stream::AssembledMessage;
use harness_llm::types::ChatMessage;
use harness_llm::{ChatRequest, OxenClient};
use tokio_util::sync::CancellationToken;

use crate::error::AgentError;
use crate::event::AgentEvent;
use crate::{budget, compact};

use super::{Agent, CallOutcome, PrefireSummary};

/// Compaction keeps the latest few tool outputs verbatim.
const KEEP_RECENT_TOOLS: usize = 2;
/// …and the last few whole turns.
const KEEP_RECENT_TURNS: usize = 3;

/// A compaction frees down to this percentage of its budget, not just to
/// the line. Every compaction rewrites the prefix the provider has cached,
/// so the request after it is billed in full: stopping at the line means
/// the next tool round overflows and pays that again. Each rewrite costs
/// what is kept and buys what was freed, so the band is the price of
/// context growth; at 70% a session pays about 40% less for it than at 80%.
const PRUNE_RECOVERY_PERCENT: usize = 70;

/// At this percentage of the budget compaction works to, a summary starts
/// cooking speculatively in the background (see [`Agent::maybe_prefire`]) so
/// it's warm when the line is crossed and a splice is due.
const PREFIRE_THRESHOLD_PERCENT: usize = 85;

/// A turn that ends waiting on background work prepares a summary when the
/// transcript is at least this percentage of the budget (see
/// [`Agent::prepare_for_idle`]). Below it, a wake-up on a cold cache is
/// cheap enough to leave the conversation verbatim.
const IDLE_PREFIRE_PERCENT: usize = 25;

/// How hard a compaction must try.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pressure {
    /// Over a target the provider doesn't enforce (the resident cap, or the
    /// window's budget on first crossing): compact only if that frees a
    /// band's worth of room. A rewrite that frees a sliver is billed like
    /// one that frees a lot, so a small one is worse than none.
    Soft,
    /// Over what the provider accepts: free whatever can be freed.
    Hard,
}

impl Agent {
    /// The budget compaction works to: the resident cap, when that is
    /// tighter than what the window allows.
    pub(super) fn compaction_target(&self, budget: usize) -> usize {
        budget::estimate_tokens_for_chars(self.config.max_resident_context_chars).min(budget)
    }

    /// Keep the next request within the context window, returning the raw
    /// (uncalibrated) prompt-token estimate for the transcript that will be sent.
    ///
    /// The estimate is calibrated by the latest real usage before the check, so
    /// it tracks reality (the raw code under-counts at ~4 chars/token). On
    /// overflow it compacts — pruning stale tool output, or summarizing old
    /// turns — rather than hard-stopping, and only errors if even a compacted
    /// transcript still can't fit.
    pub(super) async fn fit_context<F>(
        &mut self,
        budget: usize,
        window: usize,
        on_event: &mut F,
    ) -> Result<usize, AgentError>
    where
        F: FnMut(&AgentEvent),
    {
        let target = self.compaction_target(budget);
        if self.prompt_cache_is_cold() {
            self.compact_while_cold(target, on_event).await;
        }
        let mut raw = self.raw_context_tokens();
        if self.calibrated(raw) > target {
            // Best effort: a single long turn may legitimately outgrow the
            // target. The provider's window remains authoritative.
            self.compact_to_fit(target, Pressure::Soft, on_event)
                .await?;
            // Only a compaction changes the transcript; re-estimate just then.
            raw = self.raw_context_tokens();
        }
        if self.calibrated(raw) <= budget {
            // Nearing the line: start preparing the summary in the background
            // now, so when compaction actually triggers the summary is
            // already warm and the turn doesn't stall on a model call it
            // could have made minutes earlier.
            if self.calibrated(raw).saturating_mul(100)
                >= target.saturating_mul(PREFIRE_THRESHOLD_PERCENT)
            {
                self.maybe_prefire();
            }
            return Ok(raw);
        }
        let fit = self
            .compact_to_fit(budget, Pressure::Hard, on_event)
            .await?;
        let raw = self.raw_context_tokens();
        if !fit || self.calibrated(raw) > budget {
            return Err(AgentError::ContextWindowExceeded {
                used: self.calibrated(raw),
                window,
            });
        }
        Ok(raw)
    }

    /// Free context so the next request fits `budget`, returning whether it
    /// now does. Emits an [`AgentEvent::Compacted`] for each stage that does
    /// work. Mutates only the in-memory transcript — the history store keeps
    /// the full record.
    ///
    /// Two tools, and the cheaper one first (see [`compact`]): stubbing stale
    /// tool output keeps the conversation's shape and needs no model call,
    /// so it runs whenever there is a margin's worth to stub (the distance
    /// from the band to the budget, which is what a rewrite should buy).
    /// When there isn't — the old output is already stubbed and what fills
    /// the context is the conversation itself — the oldest turns are
    /// summarized instead. Pruning what little is left would fit for a round
    /// and then overflow again, a rewrite of the cached prefix per round
    /// that leaves the model with only its last two tool results to work
    /// from.
    pub(super) async fn compact_to_fit<F>(
        &mut self,
        budget: usize,
        pressure: Pressure,
        on_event: &mut F,
    ) -> Result<bool, AgentError>
    where
        F: FnMut(&AgentEvent),
    {
        let band = budget.saturating_mul(PRUNE_RECOVERY_PERCENT) / 100;
        let margin = self.raw_chars(budget.saturating_sub(band));
        let prunable = self.prunable_chars(&self.messages);
        if prunable >= margin {
            self.prune_to(band, on_event);
            let fits = self.fits_budget(budget);
            if fits || pressure == Pressure::Soft {
                return Ok(fits);
            }
        }

        // Pruning has run dry. A summary of the oldest turns, with whatever
        // stale output the kept turns still hold, is the other way to free
        // that much.
        let recovers =
            compact::summary_cut_index(&self.messages, KEEP_RECENT_TURNS).is_some_and(|cut| {
                let summarized = &self.messages[self.transcript_start()..cut];
                let span: usize = summarized.iter().map(budget::message_chars).sum();
                span.saturating_add(self.carried_reasoning_chars(summarized))
                    .saturating_add(self.prunable_chars(&self.messages[cut..]))
                    >= margin
            });
        if recovers {
            self.summarize_to_fit(budget, on_event).await?;
            // The prefix is rewritten now: what pruning offers toward the
            // band comes in the same rewrite.
            self.prune_to(band, on_event);
        } else if pressure == Pressure::Soft {
            // One long turn can still hold a margin's worth of reasoning from
            // its earlier steps, which is worth less than the latest.
            let earlier = &self.messages[..compact::before_latest_reply(&self.messages)];
            let stale = compact::prunable_tool_chars(&self.messages, KEEP_RECENT_TOOLS)
                .saturating_add(self.carried_reasoning_chars(earlier));
            if stale < margin {
                return Ok(false);
            }
        }
        // Whatever it takes to fit: every stale result and all but the latest
        // reasoning, then a summary even though it frees little.
        if !self.fits_budget(budget) {
            let freed = compact::prune_tool_results(&mut self.messages, KEEP_RECENT_TOOLS)
                + compact::prune_earlier_reasoning(&mut self.messages);
            self.note_pruned(freed, on_event);
        }
        if !recovers && pressure == Pressure::Hard && !self.fits_budget(budget) {
            self.summarize_to_fit(budget, on_event).await?;
        }
        if pressure == Pressure::Hard && !self.fits_budget(budget) {
            let freed = compact::prune_all_reasoning(&mut self.messages);
            self.note_pruned(freed, on_event);
        }
        Ok(self.fits_budget(budget))
    }

    /// Summarize the oldest turns into a single message. A summary prepared
    /// speculatively in the background (see [`Agent::maybe_prefire`]) is
    /// spliced in first — usually making the synchronous model call
    /// unnecessary, so compaction costs no wall-clock the user can feel.
    /// When that didn't free enough to fit `budget`, a synchronous pass
    /// re-summarizes the remainder: the fresh summary message participates
    /// via the prompt's carry-forward instruction, so nothing it held is
    /// lost. The cut is on a user-turn boundary, so no tool result is
    /// orphaned from its call; a transcript with too few turns is left alone.
    async fn summarize_to_fit<F>(
        &mut self,
        budget: usize,
        on_event: &mut F,
    ) -> Result<(), AgentError>
    where
        F: FnMut(&AgentEvent),
    {
        if self.consume_prefire(on_event).await && self.fits_budget(budget) {
            return Ok(());
        }
        let Some(cut) = compact::summary_cut_index(&self.messages, KEEP_RECENT_TURNS) else {
            return Ok(());
        };
        let job = self.summary_job(cut);
        let _slot = self
            .tree_call_slot(&tokio_util::sync::CancellationToken::new())
            .await?;
        let run = run_summary(&self.client, job).await;
        self.record_summary_run(&run);
        // Nothing usable came back: the turn can't go on without room.
        let summary = run.result?;
        self.apply_summary(cut, &summary, "summarized earlier conversation", on_event);
        Ok(())
    }

    /// What [`Agent::prune_to`] could take from `messages`: stale tool output,
    /// and the reasoning behind answers the user already has.
    fn prunable_chars(&self, messages: &[ChatMessage]) -> usize {
        let answered = &messages[..compact::answered_len(messages)];
        compact::prunable_tool_chars(messages, KEEP_RECENT_TOOLS)
            .saturating_add(self.carried_reasoning_chars(answered))
    }

    /// Stub stale tool output, oldest first, until the transcript is down to
    /// `band`. Reads a later read already covers go first: pure duplication.
    /// Then the reasoning behind answers the user already has.
    fn prune_to<F>(&mut self, band: usize, on_event: &mut F)
    where
        F: FnMut(&AgentEvent),
    {
        let mut freed = compact::prune_superseded_reads(&mut self.messages);
        freed += compact::prune_answered_reasoning(&mut self.messages);
        let target = self.chars_over_budget(band);
        freed += compact::prune_tool_results_to_free(&mut self.messages, KEEP_RECENT_TOOLS, target);
        self.note_pruned(freed, on_event);
    }

    /// Persist and announce a prune that freed something.
    fn note_pruned<F>(&mut self, freed: usize, on_event: &mut F)
    where
        F: FnMut(&AgentEvent),
    {
        if freed == 0 {
            return;
        }
        self.count_compaction();
        self.cache_state.rewrite.get_or_insert("prune");
        self.save_context_snapshot();
        on_event(&AgentEvent::Compacted {
            detail: format!("pruned ~{freed} chars of older tool output and reasoning"),
            total: self.compactions,
        });
    }

    /// How many times this run's context has been compacted, for the context
    /// meter.
    pub fn compactions(&self) -> usize {
        self.compactions
    }

    /// Count a transcript rewrite, once per request: a prune and a summary
    /// made for the same request are one compaction. Call before marking
    /// `cache_state.rewrite`, which the next request clears.
    fn count_compaction(&mut self) {
        if !matches!(self.cache_state.rewrite, Some("prune" | "summary")) {
            self.compactions += 1;
        }
    }

    /// Whether the provider has likely dropped its cached copy of the
    /// prefix: nothing was sent for longer than its cache keeps one.
    fn prompt_cache_is_cold(&self) -> bool {
        self.last_model_call
            .is_some_and(|at| at.elapsed() >= self.cache_state.ttl(self.config.prompt_cache_ttl))
    }

    /// Compact while the provider's cache is cold. The next request is
    /// billed in full whatever it holds, so a rewrite of the prefix is free
    /// and a smaller transcript is the only saving on offer: a summary
    /// prepared before the wait (see [`Agent::prepare_for_idle`]) is spliced
    /// in, and stale tool output goes down to the band. Best effort: no
    /// model call is made here, and nothing fails the turn.
    async fn compact_while_cold<F>(&mut self, target: usize, on_event: &mut F)
    where
        F: FnMut(&AgentEvent),
    {
        self.consume_prefire(on_event).await;
        let band = target.saturating_mul(PRUNE_RECOVERY_PERCENT) / 100;
        let resident = self.context_tokens();
        if resident > band {
            self.prune_to(band, on_event);
            return;
        }
        // A long session can be expensive to reload well below its cap.
        // Only reclaim old tools outside the three latest user turns.
        if resident >= target.saturating_mul(IDLE_PREFIRE_PERCENT) / 100 {
            if let Some(cut) = compact::summary_cut_index(&self.messages, KEEP_RECENT_TURNS) {
                let keep = self.messages[cut..]
                    .iter()
                    .filter(|m| m.role == "tool")
                    .count();
                let goal =
                    self.chars_over_budget(resident.saturating_mul(PRUNE_RECOVERY_PERCENT) / 100);
                let freed = compact::prune_tool_results_to_free(
                    &mut self.messages,
                    keep.max(KEEP_RECENT_TOOLS),
                    goal,
                );
                self.note_pruned(freed, on_event);
            }
        }
    }

    /// Get ready for a wait that may outlast the provider's prompt cache: a
    /// turn is ending with background work still running (a scheduled
    /// check-in, a training run), and whatever wakes the agent next will
    /// re-read the conversation at full price. While the cache is still
    /// warm, a summary costs a fraction of that, so it is prepared now and
    /// spliced in only if the wake-up does arrive cold (see
    /// [`Agent::compact_while_cold`]); a quick return finds the
    /// conversation untouched.
    pub(super) fn prepare_for_idle(&mut self, budget: usize) {
        let floor = self
            .compaction_target(budget)
            .saturating_mul(IDLE_PREFIRE_PERCENT)
            / 100;
        let resident = self.context_tokens();
        if resident >= floor {
            self.maybe_prefire();
        }
    }

    /// How many transcript characters must go for the prompt to fit `budget`
    /// (with a little slack, since the estimate is a heuristic), in the raw
    /// units the pruner counts.
    fn chars_over_budget(&self, budget: usize) -> usize {
        let raw = self.raw_context_tokens();
        let over = self.calibrated(raw).saturating_sub(budget);
        self.raw_chars(over).saturating_mul(11) / 10
    }

    /// `tokens` of calibrated prompt as transcript characters: the
    /// calibration undone, so the figure is in the raw units the pruner
    /// counts.
    fn raw_chars(&self, tokens: usize) -> usize {
        let raw = self.raw_context_tokens();
        let calibrated = self.calibrated(raw).max(1);
        budget::chars_for_tokens(tokens.saturating_mul(raw) / calibrated)
    }

    /// Record a summarization call's spend against the summary model under the
    /// `"summary"` kind — the one policy for every prefire accounting path.
    pub(super) fn record_summary_usage(&self, prompt: usize, completion: usize) {
        self.record_usage_event(
            self.summary_model(),
            prompt,
            completion,
            "summary",
            &CallOutcome::default(),
        );
    }

    /// Record every call a summary run made, with what the provider served
    /// from cache, so a summary read off the cached prefix is priced as one.
    fn record_summary_run(&self, run: &SummaryRun) {
        for call in &run.calls {
            match &call.reply {
                Some(assembled) => {
                    self.note_dropped_effort(assembled, &call.model, "summary");
                    let (prompt, completion) =
                        budget::split_oneshot_usage(assembled, call.prompt_estimate);
                    let usage = assembled.usage.as_ref();
                    let tier = harness_core::billed_tier(
                        call.service_tier.as_deref(),
                        assembled.service_tier.as_deref(),
                    );
                    self.record_usage_event(
                        &harness_core::billing_key(&call.model, tier.as_deref()),
                        prompt,
                        completion,
                        "summary",
                        &CallOutcome {
                            cached_prompt_tokens: usage
                                .map_or(0, |u| u.cached_prompt_tokens() as usize),
                            cache_write_tokens: usage
                                .map_or(0, |u| u.cache_write_tokens() as usize),
                            latency_ms: Some(call.latency_ms),
                            ..CallOutcome::default()
                        },
                    );
                }
                // A request the provider refused outright (a 4xx) wasn't
                // billed; anything else may have been, so it's estimated.
                None if call.refused => {}
                None => self.record_usage_event(
                    &harness_core::billing_key(&call.model, call.service_tier.as_deref()),
                    call.prompt_estimate,
                    0,
                    "summary",
                    &CallOutcome::default(),
                ),
            }
        }
    }

    /// The calls that summarize `[transcript_start()..cut)`.
    ///
    /// When the summary runs on the conversation's own model, the first try
    /// resends the request as it was last sent and appends the instruction,
    /// so the provider reads the whole conversation from its prompt cache
    /// instead of billing the span afresh. The kept turns ride along (cached
    /// too) and are summarized briefly with the rest: asking the model to
    /// stop at a message it has to recognize by its text goes wrong when
    /// that text repeats or is empty, and a little overlap with the turns
    /// kept verbatim costs nothing. The fallback,
    /// and the only call when a cheaper summary model is configured or the
    /// conversation is too big to resend, is a compact rendering of just the
    /// span.
    pub(super) fn summary_job(&mut self, cut: usize) -> SummaryJob {
        let start = self.transcript_start();
        let rendered = compact::render_for_summary(&self.messages[start..cut]);
        let fallback = SummaryCall {
            prompt_estimate: budget::estimate_tokens_for_chars(
                compact::SUMMARY_PROMPT.len() + rendered.len(),
            ),
            request: ChatRequest::new(
                self.summary_model(),
                vec![
                    ChatMessage::system(compact::SUMMARY_PROMPT.to_string()),
                    ChatMessage::user(rendered),
                ],
            )
            .max_tokens(SUMMARY_MAX_TOKENS)
            .streaming(true)
            .with_reasoning_effort(self.config.efforts.summary.clone()),
            // Cut off is still better than nothing at this point.
            accept_truncated: true,
        };

        let live_tokens = self.context_tokens();
        // A size the provider already refused is over its real window.
        let window = self
            .refused_prompt_tokens
            .map_or(self.context_window(), |refused| {
                refused.min(self.context_window())
            });
        let fits = live_tokens.saturating_add(SUMMARY_MAX_TOKENS + 1_000) < window;
        if self.summary_model() != self.config.model || !fits {
            return SummaryJob {
                calls: vec![fallback],
            };
        }
        let (mut outbound, _) = self.prepare_outbound();
        outbound.push(ChatMessage::user(compact::live_summary_instruction(
            KEEP_RECENT_TURNS,
        )));
        let anchors = self
            .config
            .prompt_cache
            .anchors_for(&self.config.model, &outbound);
        let live = SummaryCall {
            prompt_estimate: live_tokens,
            // Same model, tools, tier and anchors as the turn's requests, so
            // the prefix is byte-for-byte the one the provider has cached.
            request: ChatRequest::new(&self.config.model, outbound)
                .with_tools(self.tool_definitions())
                .max_tokens(SUMMARY_MAX_TOKENS)
                .streaming(true)
                .with_service_tier(self.config.service_tier.clone())
                .with_reasoning_effort(self.config.reasoning_effort.clone())
                .with_cache_anchors(anchors),
            accept_truncated: false,
        };
        SummaryJob {
            calls: vec![live, fallback],
        }
    }

    /// Where the summarizable transcript begins: past the leading system
    /// prompt when there is one.
    pub(super) fn transcript_start(&self) -> usize {
        usize::from(self.messages.first().is_some_and(|m| m.role == "system"))
    }

    /// Replace `[transcript_start()..cut)` with one summary message, then do
    /// everything a splice obligates: drop any in-flight prefire (its prefix
    /// is now stale), persist the compact snapshot, and tell the host. The
    /// one place splice bookkeeping lives, so the prefire and synchronous
    /// paths can't drift on it.
    pub(super) fn apply_summary<F>(
        &mut self,
        cut: usize,
        summary: &str,
        detail: &str,
        on_event: &mut F,
    ) where
        F: FnMut(&AgentEvent),
    {
        let start = self.transcript_start();
        // The files the session touched survive the summary verbatim: a
        // summary that forgets a path sends the model back to grep for what
        // it already found.
        let files = compact::files_block(&self.tools);
        let note = ChatMessage::user(format!("{}\n{}{}", compact::SUMMARY_MARKER, summary, files));
        let first_kept = self.last_persisted_seq + 1 - (self.messages.len() - cut) as i64;
        self.working_memory.discard_before(first_kept);
        self.messages.splice(start..cut, std::iter::once(note));
        self.invalidate_prefire();
        self.count_compaction();
        self.cache_state.rewrite = Some("summary");
        self.save_context_snapshot();
        on_event(&AgentEvent::Compacted {
            detail: detail.to_string(),
            total: self.compactions,
        });
    }

    /// Kick off a background summarization of the oldest turns if none is in
    /// flight. Called when the transcript nears (but hasn't hit) the budget;
    /// the result is consumed by [`Agent::consume_prefire`] when compaction
    /// actually triggers. Costs one speculative model call; if compaction
    /// never triggers the result is simply dropped.
    pub(super) fn maybe_prefire(&mut self) {
        if self.prefire.is_some() {
            return;
        }
        let Some(cut) = compact::summary_cut_index(&self.messages, KEEP_RECENT_TURNS) else {
            return;
        };
        let start = self.transcript_start();
        if cut <= start {
            return;
        }
        let job = self.summary_job(cut);
        // The first call's approximate input cost, kept so its spend is
        // accounted if the task is dropped before it reports.
        let prompt_estimate = job.calls.first().map_or(0, |c| c.prompt_estimate);
        let client = self.client.clone();
        // A lane's prefire waits its turn like any of its calls.
        let slots = (self.config.depth > 0)
            .then(|| self.config.tree.clone())
            .flatten();
        let handle = tokio::spawn(async move {
            let _slot = match &slots {
                Some(tree) => tree.call_slot().await.ok(),
                None => None,
            };
            run_summary(&client, job).await
        });
        self.prefire = Some(PrefireSummary {
            cut,
            prompt_estimate,
            handle,
        });
    }

    /// Splice in the prefire summary if one is ready and still valid,
    /// returning whether the transcript changed. Validity holds because the
    /// transcript is append-only between splices, and every splice calls
    /// [`Agent::invalidate_prefire`] (see [`Agent::apply_summary`]) — a
    /// prefire that survives to this point covers an intact prefix. A
    /// failed or empty summary is discarded (its estimated spend still
    /// accounted) and the caller falls back to the synchronous path.
    pub(super) async fn consume_prefire<F>(&mut self, on_event: &mut F) -> bool
    where
        F: FnMut(&AgentEvent),
    {
        let Some(pre) = self.prefire.take() else {
            return false;
        };
        let start = self.transcript_start();
        if pre.cut <= start || pre.cut > self.messages.len() {
            // Defensive: shouldn't happen while every splice invalidates.
            self.record_summary_usage(pre.prompt_estimate, 0);
            pre.handle.abort();
            return false;
        }
        // Usually already finished; if the hard threshold arrived first, this
        // waits out the remainder — no worse than the synchronous call.
        let Ok(run) = pre.handle.await else {
            self.record_summary_usage(pre.prompt_estimate, 0);
            return false;
        };
        // Account the speculative calls' spend (provider-reported when
        // available, estimated otherwise) — same policy as [`Agent::complete`].
        self.record_summary_run(&run);
        let Ok(summary) = run.result else {
            return false;
        };
        self.apply_summary(
            pre.cut,
            &summary,
            "summarized earlier conversation (prepared in background)",
            on_event,
        );
        true
    }
}

/// The most a compaction summary may run to. Uncapped, a rambling summary
/// could spend the model's whole reply limit at output rates, and a summary
/// that long defeats its purpose.
const SUMMARY_MAX_TOKENS: usize = 8_000;

/// One way to ask for a summary.
pub(crate) struct SummaryCall {
    request: ChatRequest,
    /// Approximate input tokens, for accounting when the provider reports
    /// no usage.
    prompt_estimate: usize,
    /// Whether a summary cut off at `SUMMARY_MAX_TOKENS` still counts.
    accept_truncated: bool,
}

/// Summary calls to try in order until one returns a usable summary.
pub(crate) struct SummaryJob {
    calls: Vec<SummaryCall>,
}

/// What one summary call cost, for accounting.
pub(crate) struct SummaryAttempt {
    reply: Option<AssembledMessage>,
    /// The model the call asked, and the tier it asked to run on.
    model: String,
    service_tier: Option<String>,
    /// The provider refused the request outright (a 4xx), so billed nothing.
    refused: bool,
    prompt_estimate: usize,
    latency_ms: u64,
}

/// Every call a summary job made, and the summary it settled on.
pub(crate) struct SummaryRun {
    calls: Vec<SummaryAttempt>,
    result: Result<String, harness_llm::LlmError>,
}

/// Run a summary job — free of `&self` so the background prefire can run it
/// on a spawned task while the agent keeps working. Usage is accounted by
/// the caller from the returned attempts.
async fn run_summary(client: &OxenClient, job: SummaryJob) -> SummaryRun {
    let mut calls = Vec::new();
    let mut result = Err(harness_llm::LlmError::Stream(
        "no summary call was made".into(),
    ));
    for call in job.calls {
        let started = std::time::Instant::now();
        let reply = client
            .stream_chat(&call.request, &CancellationToken::new(), |_| {})
            .await;
        let latency_ms = started.elapsed().as_millis() as u64;
        match reply {
            Ok(assembled) => {
                let summary = usable_summary(&assembled, call.accept_truncated);
                calls.push(SummaryAttempt {
                    reply: Some(assembled),
                    model: call.request.model.clone(),
                    service_tier: call.request.service_tier.clone(),
                    refused: false,
                    prompt_estimate: call.prompt_estimate,
                    latency_ms,
                });
                match summary {
                    Some(text) => {
                        result = Ok(text);
                        break;
                    }
                    None => {
                        result = Err(harness_llm::LlmError::Stream(
                            "the summary came back empty, cut off, or as a tool call".into(),
                        ))
                    }
                }
            }
            Err(e) => {
                let refused = matches!(
                    &e,
                    harness_llm::LlmError::Api { status, .. } if (400..500).contains(status)
                );
                calls.push(SummaryAttempt {
                    reply: None,
                    model: call.request.model.clone(),
                    service_tier: call.request.service_tier.clone(),
                    refused,
                    prompt_estimate: call.prompt_estimate,
                    latency_ms,
                });
                result = Err(e);
            }
        }
    }
    SummaryRun { calls, result }
}

/// The summary a reply carries, if it is one. A model asked to stop and
/// summarize mid-task sometimes calls a tool instead, and a summary cut off
/// at the length limit loses its last sections, which say what was in
/// progress; both are refused when there is a fallback to try.
fn usable_summary(assembled: &AssembledMessage, accept_truncated: bool) -> Option<String> {
    let text = assembled.content.trim();
    if text.is_empty() || assembled.wants_tools() {
        return None;
    }
    if assembled.finish_reason.as_deref() == Some("length") {
        if !accept_truncated {
            return None;
        }
        return Some(format!("{text}\n[summary cut off at its length limit]"));
    }
    Some(text.to_string())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use harness_llm::OxenClient;
    use harness_store::HistoryStore;
    use harness_tools::ToolRegistry;

    use crate::test_support::{sse_prose, test_session};
    use crate::{Agent, AgentConfig, AgentError, AgentEvent};

    use super::*;

    #[tokio::test]
    async fn run_turn_stops_when_context_window_is_exhausted() {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        // A 1-token window can't fit any real prompt, so the budget check trips
        // on the first iteration — before any network call is attempted.
        let config = AgentConfig {
            model: "claude-opus-4-8".into(),
            system_prompt: None,
            context_window: Some(1),
            response_reserve: Some(0),
            ..AgentConfig::default()
        };
        let client = OxenClient::new("http://127.0.0.1:1/api/ai", "key", "claude-opus-4-8");
        let mut agent = Agent::new(client, ToolRegistry::new(), store, session, config).unwrap();

        let err = agent
            .run_turn("please do something that needs more than one token", |_| {})
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::ContextWindowExceeded { .. }));
    }

    #[tokio::test]
    async fn a_prefired_summary_is_consumed_when_compaction_triggers() {
        let mut server = mockito::Server::new_async().await;
        // Defined first so the background summarization request (the only one
        // whose body carries the structured summary prompt) matches it and
        // ordinary turn requests fall through to the mocks below. expect(1)
        // also proves the synchronous summarize path never ran.
        let summary = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("Structure the summary".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("PREFIRED SUMMARY"))
            .expect(1)
            .create_async()
            .await;
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("ok"))
            .expect(1)
            .create_async()
            .await;
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("done"))
            .expect(1)
            .create_async()
            .await;

        // Seed three turns of big assistant prose — nothing for the
        // tool-prune stage to reclaim, so only summarization can free room.
        // ~24k chars ≈ 6k tokens: above 85% of the 7000 budget, below 100%.
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "qwen3-8b");
        let big = "x".repeat(8000);
        for i in 0..3 {
            store
                .append_message(&session, &ChatMessage::user(format!("q{i}")))
                .unwrap();
            store
                .append_message(&session, &ChatMessage::assistant(big.clone()))
                .unwrap();
        }
        let client = OxenClient::new(server.url(), "key", "qwen3-8b");
        let config = AgentConfig {
            model: "qwen3-8b".into(),
            system_prompt: None,
            context_window: Some(7000),
            response_reserve: Some(0),
            ..AgentConfig::default()
        };
        let mut agent =
            Agent::resume_from_store(client, ToolRegistry::new(), store, session, config).unwrap();

        // Turn 1 fits but crosses the 85% prefire line: the background
        // summarization is spawned; the turn itself completes normally.
        let out = agent.run_turn("continue", |_| {}).await.unwrap();
        assert_eq!(out, "ok");
        assert!(agent.prefire.is_some(), "the prefire should be in flight");

        // Turn 2 pushes the transcript over budget: compaction consumes the
        // warm summary instead of making a synchronous model call.
        let mut details = Vec::new();
        let out = agent
            .run_turn("y".repeat(8000), |e| {
                if let AgentEvent::Compacted { detail, .. } = e {
                    details.push(detail.clone());
                }
            })
            .await
            .unwrap();
        assert_eq!(out, "done");
        assert!(
            details.iter().any(|d| d.contains("prepared in background")),
            "compaction should have used the prefired summary: {details:?}"
        );
        let note = agent
            .messages()
            .iter()
            .find(|m| {
                m.content_text()
                    .is_some_and(|t| t.contains("PREFIRED SUMMARY"))
            })
            .expect("the prefired summary should be spliced into the transcript");
        assert_eq!(note.role, "user");
        summary.assert_async().await;
    }

    /// An overflow by a hair prunes down to the recovery band, not just under
    /// the line: otherwise every following tool round overflows again and
    /// stubs one more result, rewriting the cached prefix each time.
    #[tokio::test]
    async fn pruning_frees_down_to_the_recovery_band_not_just_the_overflow() {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "qwen3-8b");
        let big = "x".repeat(4000);
        for i in 0..10 {
            store
                .append_message(&session, &ChatMessage::user(format!("q{i}")))
                .unwrap();
            store
                .append_message(
                    &session,
                    &ChatMessage::tool_result(format!("t{i}"), big.clone()),
                )
                .unwrap();
        }
        let client = OxenClient::new("http://127.0.0.1:1/api/ai", "key", "qwen3-8b");
        let config = AgentConfig {
            model: "qwen3-8b".into(),
            system_prompt: None,
            ..AgentConfig::default()
        };
        let mut agent =
            Agent::resume_from_store(client, ToolRegistry::new(), store, session, config).unwrap();
        let before = budget::estimate_prompt_tokens(&agent.messages, &[]);
        // Over by a sliver: one stub would do to get under the line.
        let limit = before - 10;

        let fit = agent
            .compact_to_fit(limit, Pressure::Hard, &mut |_| {})
            .await
            .unwrap();

        assert!(fit);
        let after = budget::estimate_prompt_tokens(&agent.messages, &[]);
        assert!(
            after <= limit * PRUNE_RECOVERY_PERCENT / 100,
            "pruned only to {after} of {limit}"
        );
        let stubbed = agent
            .messages
            .iter()
            .filter(|m| m.content_text().is_some_and(|t| t.contains("elided")))
            .count();
        assert!(
            (2..8).contains(&stubbed),
            "the band, not every prunable result: {stubbed} stubbed"
        );
    }

    /// A server whose every reply is a prose summary.
    async fn summary_server(text: &str) -> (mockito::ServerGuard, mockito::Mock) {
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose(text))
            .create_async()
            .await;
        (server, mock)
    }

    fn has_summary(agent: &Agent) -> bool {
        agent.messages.iter().any(|m| {
            m.content_text()
                .is_some_and(|t| t.starts_with(compact::SUMMARY_MARKER))
        })
    }

    fn stubbed(agent: &Agent) -> usize {
        agent
            .messages
            .iter()
            .filter(|m| m.content_text().is_some_and(|t| t.contains("elided")))
            .count()
    }

    /// When the stale tool output is nearly all stubbed already, one more
    /// stub would fit the next request and no more: every round after it
    /// overflows again and rewrites the cached prefix. The oldest turns are
    /// summarized instead, which recovers the band in one rewrite.
    #[tokio::test]
    async fn a_prune_that_would_free_a_sliver_gives_way_to_a_summary() {
        let (server, summary) = summary_server("THE SUMMARY").await;
        let mut agent = prose_agent(&server.url(), Default::default());
        // One stale tool result, enough on its own to get under the line.
        agent
            .messages
            .insert(2, ChatMessage::tool_result("t0", "x".repeat(1500)));
        let limit = budget::estimate_prompt_tokens(&agent.messages, &[]) - 10;

        let fit = agent
            .compact_to_fit(limit, Pressure::Soft, &mut |_| {})
            .await
            .unwrap();

        assert!(fit);
        assert!(has_summary(&agent), "summarized: {:?}", agent.messages);
        assert!(
            agent.fits_budget(limit * PRUNE_RECOVERY_PERCENT / 100),
            "one rewrite recovers the band"
        );
        summary.expect(1).assert_async().await;
    }

    /// One long turn with nothing left to prune and no turn boundary to
    /// summarize at. Over a target the provider doesn't enforce, the
    /// transcript is left alone (and its cached prefix intact); over the
    /// provider's own limit, whatever can go does.
    #[tokio::test]
    async fn a_soft_compaction_that_would_free_a_sliver_leaves_the_transcript_alone() {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "qwen3-8b");
        store
            .append_message(&session, &ChatMessage::user("do the work"))
            .unwrap();
        for i in 0..6 {
            store
                .append_message(&session, &ChatMessage::assistant("y".repeat(4000)))
                .unwrap();
            store
                .append_message(
                    &session,
                    &ChatMessage::tool_result(format!("t{i}"), "x".repeat(400)),
                )
                .unwrap();
        }
        let client = OxenClient::new("http://127.0.0.1:1/api/ai", "key", "qwen3-8b");
        let config = AgentConfig {
            model: "qwen3-8b".into(),
            system_prompt: None,
            ..AgentConfig::default()
        };
        let mut agent =
            Agent::resume_from_store(client, ToolRegistry::new(), store, session, config).unwrap();
        let sent = agent.messages.clone();
        let limit = budget::estimate_prompt_tokens(&agent.messages, &[]) - 10;

        let mut events = 0;
        let fit = agent
            .compact_to_fit(limit, Pressure::Soft, &mut |_| events += 1)
            .await
            .unwrap();
        assert!(!fit);
        assert_eq!(agent.messages, sent, "nothing the provider cached changed");
        assert_eq!(events, 0);

        let fit = agent
            .compact_to_fit(limit, Pressure::Hard, &mut |_| {})
            .await
            .unwrap();
        assert!(fit);
        assert_eq!(stubbed(&agent), 4, "all but the latest two results");
    }

    /// A long turn's earlier reasoning is worth a rewrite even over a soft
    /// target, when there is no tool output to stub and no turn to summarize.
    #[tokio::test]
    async fn a_long_turn_over_its_target_sheds_all_but_its_latest_reasoning() {
        let mut agent = prose_agent("http://127.0.0.1:1/api/ai", Default::default());
        let author = agent.config.model.clone();
        agent.messages = vec![ChatMessage::user("do the work")];
        for i in 0..4 {
            let call = harness_llm::ToolCall {
                id: format!("t{i}"),
                kind: "function".into(),
                function: harness_llm::FunctionCall {
                    name: "look".into(),
                    arguments: "{}".into(),
                },
            };
            agent.messages.push(ChatMessage {
                reasoning: Some(harness_llm::types::Reasoning {
                    author: author.clone(),
                    field: harness_llm::types::ReasoningField::ReasoningContent,
                    text: "r".repeat(8000),
                }),
                ..ChatMessage::assistant_with_tools(String::new(), vec![call])
            });
            agent
                .messages
                .push(ChatMessage::tool_result(format!("t{i}"), "ok"));
        }
        let limit = agent.context_tokens() - 10;

        let fit = agent
            .compact_to_fit(limit, Pressure::Soft, &mut |_| {})
            .await
            .unwrap();

        assert!(fit);
        let kept = agent.messages.iter().enumerate();
        let kept: Vec<_> = kept.filter(|(_, m)| m.reasoning.is_some()).collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].0, 7, "the latest reply's");
    }

    /// The provider's own limit outranks the latest reasoning: the request is
    /// still whole without it, and an error would block every retry too.
    #[tokio::test]
    async fn the_latest_reasoning_goes_before_a_hard_limit_ends_the_turn() {
        let mut agent = prose_agent("http://127.0.0.1:1/api/ai", Default::default());
        agent.messages = vec![ChatMessage::user("think"), ChatMessage::assistant("ok")];
        let bare = agent.context_tokens();
        agent.messages[1].reasoning = Some(harness_llm::types::Reasoning {
            author: agent.config.model.clone(),
            field: harness_llm::types::ReasoningField::ReasoningContent,
            text: "r".repeat(8000),
        });
        // An unanswered step, so the reasoning isn't already settled.
        agent.messages[1].tool_calls = Some(Vec::new());
        let budget = bare + 100;

        let fit = agent
            .compact_to_fit(budget, Pressure::Soft, &mut |_| {})
            .await
            .unwrap();
        assert!(!fit);
        assert!(agent.messages[1].reasoning.is_some());

        agent
            .fit_context(budget, budget, &mut |_| {})
            .await
            .unwrap();
        assert!(agent.messages[1].reasoning.is_none());
    }

    /// A long turn over its soft target isn't left to grow for good: once
    /// the stale output it has piled up is worth a rewrite, it is stubbed.
    #[tokio::test]
    async fn a_long_turn_over_its_target_is_pruned_once_a_margin_has_built_up() {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "qwen3-8b");
        store
            .append_message(&session, &ChatMessage::user("do the work"))
            .unwrap();
        store
            .append_message(&session, &ChatMessage::assistant("y".repeat(20_000)))
            .unwrap();
        let client = OxenClient::new("http://127.0.0.1:1/api/ai", "key", "qwen3-8b");
        let config = AgentConfig {
            model: "qwen3-8b".into(),
            system_prompt: None,
            ..AgentConfig::default()
        };
        let mut agent =
            Agent::resume_from_store(client, ToolRegistry::new(), store, session, config).unwrap();
        // The turn is already at its target with nothing to prune.
        let limit = budget::estimate_prompt_tokens(&agent.messages, &[]);
        let margin_chars = budget::chars_for_tokens(limit * (100 - PRUNE_RECOVERY_PERCENT) / 100);

        let mut rewrites = 0;
        for i in 0..12 {
            agent
                .messages
                .push(ChatMessage::tool_result(format!("t{i}"), "x".repeat(1000)));
            let before = agent.messages.clone();
            agent
                .compact_to_fit(limit, Pressure::Soft, &mut |_| {})
                .await
                .unwrap();
            if agent.messages != before {
                rewrites += 1;
                assert!(
                    (i - KEEP_RECENT_TOOLS + 1) * 1000 >= margin_chars,
                    "rewrote the prefix for less than a margin at round {i}"
                );
            }
        }
        assert_eq!(rewrites, 1, "one rewrite, once it was worth one");
    }

    /// The summary starts cooking as the transcript nears the resident cap,
    /// which a large-window model reaches long before its window.
    #[tokio::test]
    async fn the_prefire_line_follows_the_resident_cap() {
        let (server, _summary) = summary_server("THE SUMMARY").await;
        let mut agent = prose_agent(&server.url(), Default::default());
        let resident = budget::estimate_prompt_tokens(&agent.messages, &[]);

        agent
            .fit_context(1_000_000, 1_048_576, &mut |_| {})
            .await
            .unwrap();
        assert!(agent.prefire.is_none(), "nowhere near the default cap");

        // The transcript sits at ~90% of this cap.
        agent.config.max_resident_context_chars = budget::chars_for_tokens(resident * 10 / 9);
        agent
            .fit_context(1_000_000, 1_048_576, &mut |_| {})
            .await
            .unwrap();
        assert!(agent.prefire.is_some());
    }

    /// A turn that ends waiting on background work prepares a summary while
    /// the prompt cache is warm. A wake-up after the cache has gone cold is
    /// billed in full anyway, so it starts from the summary; one that comes
    /// back in time finds the conversation as it left it.
    #[tokio::test]
    async fn a_wake_up_on_a_cold_cache_starts_from_the_summary_prepared_before_the_wait() {
        let (server, summary) = summary_server("THE SUMMARY").await;
        let mut agent = prose_agent(&server.url(), Default::default());
        let sent = agent.messages.clone();
        let resident = budget::estimate_prompt_tokens(&agent.messages, &[]);
        // Far under the budget: no compaction is due.
        let budget = resident * 3;
        agent.last_model_call = Some(std::time::Instant::now());

        agent.prepare_for_idle(budget);
        assert!(agent.prefire.is_some(), "prepared for the wait");

        agent
            .fit_context(budget, budget, &mut |_| {})
            .await
            .unwrap();
        assert_eq!(agent.messages, sent, "back within the cache's lifetime");

        agent.config.prompt_cache_ttl = std::time::Duration::ZERO;
        let mut details = Vec::new();
        agent
            .fit_context(budget, budget, &mut |e| {
                if let AgentEvent::Compacted { detail, .. } = e {
                    details.push(detail.clone());
                }
            })
            .await
            .unwrap();
        assert!(has_summary(&agent), "{details:?}");
        assert!(agent.messages.len() < sent.len());
        summary.expect(1).assert_async().await;
    }

    /// A small conversation isn't worth summarizing for a wait: waking on a
    /// cold cache costs little, and the verbatim transcript is worth more.
    #[tokio::test]
    async fn a_small_conversation_is_not_summarized_for_a_wait() {
        let mut agent = prose_agent("http://127.0.0.1:1/api/ai", Default::default());
        let resident = budget::estimate_prompt_tokens(&agent.messages, &[]);

        agent.prepare_for_idle(resident * 5);

        assert!(agent.prefire.is_none());
    }

    #[tokio::test]
    async fn idle_resume_reclaims_old_reads_below_the_regular_prune_threshold() {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "m");
        for i in 0..10 {
            store
                .append_message(&session, &ChatMessage::user(format!("q{i}")))
                .unwrap();
            store
                .append_message(
                    &session,
                    &ChatMessage::tool_result(format!("t{i}"), "x".repeat(8000)),
                )
                .unwrap();
        }
        store
            .record_model_usage_detailed(
                "m",
                "test",
                1000,
                1,
                &harness_store::UsageDetail {
                    session_id: &session,
                    kind: "turn",
                    ..Default::default()
                },
            )
            .unwrap();
        let mut agent = Agent::resume_from_store(
            OxenClient::new("http://127.0.0.1:1", "k", "m"),
            ToolRegistry::new(),
            store,
            session,
            AgentConfig {
                system_prompt: None,
                ..Default::default()
            },
        )
        .unwrap();
        let start = agent.context_tokens();
        let budget = start * 2;
        agent
            .fit_context(budget, budget, &mut |_| {})
            .await
            .unwrap();
        assert_eq!(agent.context_tokens(), start);
        agent.config.prompt_cache_ttl = std::time::Duration::ZERO;
        agent
            .fit_context(budget, budget, &mut |_| {})
            .await
            .unwrap();
        assert!(agent.context_tokens() * 10 <= start * 7);
        for msg in &agent.messages[14..] {
            if msg.role == "tool" {
                assert_eq!(msg.content_text().unwrap().len(), 8000);
            }
        }
    }

    /// With the cache cold the rewrite a prune costs is free, so stale tool
    /// output goes down to the band before the request is billed in full.
    #[tokio::test]
    async fn a_cold_cache_prunes_stale_tool_output_before_the_full_price_request() {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "qwen3-8b");
        for i in 0..10 {
            store
                .append_message(&session, &ChatMessage::user(format!("q{i}")))
                .unwrap();
            store
                .append_message(
                    &session,
                    &ChatMessage::tool_result(format!("t{i}"), "x".repeat(4000)),
                )
                .unwrap();
        }
        let client = OxenClient::new("http://127.0.0.1:1/api/ai", "key", "qwen3-8b");
        let config = AgentConfig {
            model: "qwen3-8b".into(),
            system_prompt: None,
            ..AgentConfig::default()
        };
        let mut agent =
            Agent::resume_from_store(client, ToolRegistry::new(), store, session, config).unwrap();
        let resident = budget::estimate_prompt_tokens(&agent.messages, &[]);
        // Under the budget, over its recovery band.
        let budget = resident * 10 / 9;
        agent.last_model_call = Some(std::time::Instant::now());

        agent
            .fit_context(budget, budget, &mut |_| {})
            .await
            .unwrap();
        assert_eq!(stubbed(&agent), 0, "warm: the cached prefix is left alone");

        agent.config.prompt_cache_ttl = std::time::Duration::ZERO;
        agent
            .fit_context(budget, budget, &mut |_| {})
            .await
            .unwrap();
        assert!(stubbed(&agent) > 0);
        assert!(agent.fits_budget(budget * PRUNE_RECOVERY_PERCENT / 100));
    }

    /// The turn loop is what notices the wait: a reply that ends the turn
    /// while a background task is still running prepares the summary.
    #[tokio::test]
    async fn a_turn_that_ends_waiting_on_a_background_task_prepares_for_the_wait() {
        let (server, _replies) = summary_server("I'll check back when it finishes.").await;
        let dir = tempfile::tempdir().unwrap();
        let workspace = harness_tools::sandbox::Workspace::new(dir.path()).unwrap();
        let tools = ToolRegistry::default_for_workspace(workspace);
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "qwen3-8b");
        let client = OxenClient::new(server.url(), "key", "qwen3-8b");
        let config = AgentConfig {
            model: "qwen3-8b".into(),
            system_prompt: None,
            // Small enough that two turns of conversation are worth summarizing.
            max_resident_context_chars: 40_000,
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(client, tools, store, session, config).unwrap();
        for i in 0..4 {
            agent.push(ChatMessage::user(format!("q{i}"))).unwrap();
            agent
                .push(ChatMessage::assistant("y".repeat(4000)))
                .unwrap();
        }

        agent.run_turn("anything running?", |_| {}).await.unwrap();
        assert!(agent.prefire.is_none(), "nothing to wait for");

        let tasks = agent.tools.background_tasks().unwrap().clone();
        let id = tasks
            .spawn("sleep 30", dir.path(), 1_000, &Default::default())
            .await
            .unwrap();
        agent.run_turn("start the run", |_| {}).await.unwrap();
        tasks.kill(id).await.unwrap();

        assert!(agent.prefire.is_some());
    }

    /// Reasoning behind an answered question is the first thing to go, before
    /// any tool output. The model's latest reasoning outlasts both, since its
    /// next step carries on from it. A user message that lands mid turn, like a
    /// tool's image, answers nothing. Another model is sent none of this
    /// reasoning, which leaves its chat small enough to need no cuts.
    #[tokio::test]
    async fn settled_reasoning_goes_first_and_the_latest_goes_last() {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "qwen3-8b");
        let thinking = |text: &str, calls: &[&str]| {
            let call = |id: &&str| harness_llm::ToolCall {
                id: id.to_string(),
                kind: "function".into(),
                function: harness_llm::FunctionCall {
                    name: "look".into(),
                    arguments: "{}".into(),
                },
            };
            ChatMessage {
                reasoning: Some(harness_llm::types::Reasoning {
                    author: "qwen3-8b".into(),
                    field: harness_llm::types::ReasoningField::ReasoningContent,
                    text: text.repeat(8000),
                }),
                ..ChatMessage::assistant_with_tools(
                    "Looking.".into(),
                    calls.iter().map(call).collect(),
                )
            }
        };
        let transcript = [
            ChatMessage::user("first question"),
            thinking("a", &[]),
            ChatMessage::user("second question"),
            thinking("b", &["t1"]),
            ChatMessage::tool_result("t1", "x".repeat(8000)),
            thinking("c", &["t2", "t3"]),
            ChatMessage::tool_result("t2", "y".repeat(8000)),
            ChatMessage::tool_result("t3", "z".repeat(8000)),
            ChatMessage::user_parts(vec![harness_llm::ContentPart::image(
                "data:image/png;base64,AA==",
            )]),
        ];
        for message in &transcript {
            store.append_message(&session, message).unwrap();
        }
        let client = OxenClient::new("http://127.0.0.1:1/api/ai", "key", "qwen3-8b");
        let config = AgentConfig {
            model: "qwen3-8b".into(),
            system_prompt: None,
            ..AgentConfig::default()
        };
        let mut agent =
            Agent::resume_from_store(client, ToolRegistry::new(), store, session, config).unwrap();
        let kept = |agent: &Agent| -> (Vec<usize>, usize) {
            let messages = agent.messages.iter().enumerate();
            let thoughtful = messages.filter(|(_, m)| m.reasoning.is_some());
            let outputs = agent.messages.iter().filter_map(|m| m.content_text());
            (
                thoughtful.map(|(i, _)| i).collect(),
                outputs.filter(|text| text.len() == 8000).count(),
            )
        };
        let before = agent.raw_context_tokens();

        agent.set_model("claude-haiku-4-5");
        let mut events = Vec::new();
        let record = &mut |event: &AgentEvent| events.push(event.clone());
        let sent = agent.fit_context(before * 3 / 4, before, record).await;
        assert!(sent.unwrap() < before * 3 / 4);
        assert_eq!((kept(&agent), events.len()), ((vec![1, 3, 5], 3), 0));
        agent.set_model("qwen3-8b");

        for (budget, reasoning, outputs) in [
            (before * 95 / 100, vec![3, 5], 2),
            (before * 60 / 100, vec![5], 2),
        ] {
            let fit = agent
                .compact_to_fit(budget, Pressure::Hard, &mut |_| {})
                .await;
            assert!(fit.unwrap());
            assert_eq!(kept(&agent), (reasoning, outputs), "at {budget}");
        }
    }

    /// The window estimate can be optimistic. A provider's "prompt is too
    /// long" compacts and retries once instead of ending the turn, which
    /// would have the user re-send (and re-pay for) the same prompt.
    #[tokio::test]
    async fn a_provider_overflow_compacts_and_retries_once() {
        let mut server = mockito::Server::new_async().await;
        let refused = server
            .mock("POST", "/chat/completions")
            .with_status(400)
            .with_body(r#"{"error":{"message":"prompt is too long: 9000 tokens > 8000 maximum"}}"#)
            .expect(1)
            .create_async()
            .await;
        let answered = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("fits now"))
            .expect(1)
            .create_async()
            .await;
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "qwen3-8b");
        for i in 0..6 {
            store
                .append_message(&session, &ChatMessage::user(format!("q{i}")))
                .unwrap();
            store
                .append_message(
                    &session,
                    &ChatMessage::tool_result(format!("t{i}"), "x".repeat(4000)),
                )
                .unwrap();
        }
        let config = AgentConfig {
            model: "qwen3-8b".into(),
            system_prompt: None,
            ..AgentConfig::default()
        };
        let client = OxenClient::new(server.url(), "key", "qwen3-8b");
        let mut agent =
            Agent::resume_from_store(client, ToolRegistry::new(), store, session, config).unwrap();
        let before = agent.context_tokens();

        let mut details = Vec::new();
        let out = agent
            .run_turn("go on", |e| {
                if let AgentEvent::Compacted { detail, .. } = e {
                    details.push(detail.clone());
                }
            })
            .await
            .expect("the overflow should be recovered, not end the turn");

        assert_eq!(out, "fits now");
        refused.assert_async().await;
        answered.assert_async().await;
        assert!(agent.context_tokens() < before, "{details:?}");
        assert!(details.iter().any(|d| d.contains("refused")), "{details:?}");
    }

    #[tokio::test]
    async fn a_second_provider_overflow_in_one_turn_ends_it() {
        let mut server = mockito::Server::new_async().await;
        let refused = server
            .mock("POST", "/chat/completions")
            .with_status(400)
            .with_body(r#"{"error":{"message":"prompt is too long"}}"#)
            .expect(2)
            .create_async()
            .await;
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "qwen3-8b");
        let config = AgentConfig {
            model: "qwen3-8b".into(),
            system_prompt: None,
            ..AgentConfig::default()
        };
        let client = OxenClient::new(server.url(), "key", "qwen3-8b");
        let mut agent = Agent::new(client, ToolRegistry::new(), store, session, config).unwrap();

        let err = agent.run_turn("hi", |_| {}).await.unwrap_err();

        assert!(err.llm().is_some_and(|e| e.is_context_overflow()), "{err}");
        refused.assert_async().await;
    }

    /// Five turns of big prose: nothing to prune, so only a summary frees room.
    fn prose_agent(url: &str, roles: crate::config::ModelRoles) -> Agent {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "qwen3-8b");
        for i in 0..5 {
            store
                .append_message(&session, &ChatMessage::user(format!("question {i}")))
                .unwrap();
            store
                .append_message(
                    &session,
                    &ChatMessage::assistant(format!("{i}").repeat(4000)),
                )
                .unwrap();
        }
        let config = AgentConfig {
            model: "qwen3-8b".into(),
            system_prompt: Some("be brief".into()),
            roles,
            ..AgentConfig::default()
        };
        let client = OxenClient::new(url, "key", "qwen3-8b");
        Agent::resume_from_store(client, ToolRegistry::new(), store, session, config).unwrap()
    }

    type Seen = Arc<std::sync::Mutex<Vec<serde_json::Value>>>;

    /// A request matcher that takes bodies passing `want` and records them
    /// in arrival order.
    fn recording(
        seen: &Seen,
        want: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> impl Fn(&mockito::Request) -> bool + Send + Sync + 'static {
        let sink = seen.clone();
        move |req: &mockito::Request| {
            let text = String::from_utf8_lossy(req.body().unwrap()).to_string();
            if !want(&text) {
                return false;
            }
            sink.lock()
                .unwrap()
                .push(serde_json::from_str(&text).unwrap());
            true
        }
    }

    fn message_texts(body: &serde_json::Value) -> Vec<String> {
        body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| match &m["content"] {
                serde_json::Value::String(t) => t.clone(),
                parts => parts
                    .as_array()
                    .map(|p| p.iter().filter_map(|p| p["text"].as_str()).collect())
                    .unwrap_or_default(),
            })
            .collect()
    }

    /// On the conversation's own model, the summary resends the request as
    /// the turn sends it, so the provider reads it from cache, and appends
    /// the instruction. A model that answers with a tool call instead gets
    /// the compact rendering as a fallback.
    #[tokio::test]
    async fn the_summary_resends_the_cached_prefix_and_falls_back_when_refused() {
        let mut server = mockito::Server::new_async().await;
        let seen = Seen::default();
        let live = server
            .mock("POST", "/chat/completions")
            .match_request(recording(&seen, |b| b.contains("Pause the task")))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(crate::test_support::sse_tool_call(
                "c1",
                "read_file",
                serde_json::json!({}),
            ))
            .expect(1)
            .create_async()
            .await;
        let rendered = server
            .mock("POST", "/chat/completions")
            .match_request(recording(&seen, |b| !b.contains("Pause the task")))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("RENDERED SUMMARY"))
            .expect(1)
            .create_async()
            .await;
        let mut agent = prose_agent(&server.url(), Default::default());
        let sent_by_a_turn = agent.prepare_outbound().0;

        agent
            .compact_to_fit(4_000, Pressure::Hard, &mut |_| {})
            .await
            .unwrap();

        live.assert_async().await;
        rendered.assert_async().await;
        let bodies = seen.lock().unwrap();
        let live_body = &bodies[0];
        let texts = message_texts(live_body);
        let expected: Vec<String> = sent_by_a_turn
            .iter()
            .map(|m| m.content_text().unwrap_or_default())
            .collect();
        assert_eq!(
            texts[..expected.len()],
            expected[..],
            "the prefix is resent as is"
        );
        assert_eq!(texts.len(), expected.len() + 1);
        assert!(
            texts.last().unwrap().contains("Pause the task"),
            "{}",
            texts.last().unwrap()
        );
        assert_eq!(live_body["max_tokens"], SUMMARY_MAX_TOKENS);
        let fallback = &bodies[1];
        assert!(message_texts(fallback)[0].starts_with("Summarize the following"));
        assert_eq!(fallback["max_tokens"], SUMMARY_MAX_TOKENS);
        assert!(agent.messages().iter().any(|m| m
            .content_text()
            .is_some_and(|t| t.contains("RENDERED SUMMARY"))));
    }

    /// Once a provider has refused a prompt size, the live summary (which
    /// resends the whole conversation) isn't tried at that size again.
    #[test]
    fn a_refused_prompt_size_skips_the_live_summary() {
        let mut agent = prose_agent("http://127.0.0.1:1", Default::default());
        let cut = compact::summary_cut_index(&agent.messages, KEEP_RECENT_TURNS).unwrap();
        assert_eq!(agent.summary_job(cut).calls.len(), 2);
        agent.refused_prompt_tokens = Some(agent.context_tokens());
        assert_eq!(agent.summary_job(cut).calls.len(), 1);
    }

    /// The live summary re-reads the cached prefix, so it asks for the
    /// turn's own effort: a different thinking setting would miss the cache.
    /// The fallback re-reads the span from scratch at the summary effort.
    #[test]
    fn only_the_fallback_summary_asks_for_the_summary_effort() {
        let mut agent = prose_agent("http://127.0.0.1:1", Default::default());
        agent.config.efforts.summary = Some("low".into());
        let cut = compact::summary_cut_index(&agent.messages, KEEP_RECENT_TURNS).unwrap();
        let job = agent.summary_job(cut);
        let efforts: Vec<_> = job
            .calls
            .iter()
            .map(|c| c.request.reasoning_effort.as_deref())
            .collect();
        assert_eq!(efforts, vec![None, Some("low")]);

        agent.config.reasoning_effort = Some("high".into());
        let job = agent.summary_job(cut);
        assert_eq!(
            job.calls[0].request.reasoning_effort.as_deref(),
            Some("high")
        );
    }

    /// A cheaper summary model can't read the conversation model's cache,
    /// so it gets only the compact rendering.
    #[tokio::test]
    async fn a_separate_summary_model_gets_only_the_rendered_span() {
        let mut server = mockito::Server::new_async().await;
        let seen = Seen::default();
        let summary = server
            .mock("POST", "/chat/completions")
            .match_request(recording(&seen, |_| true))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("CHEAP SUMMARY"))
            .expect(1)
            .create_async()
            .await;
        let roles = crate::config::ModelRoles {
            summary: Some("cheap-model".into()),
            ..Default::default()
        };
        let mut agent = prose_agent(&server.url(), roles);

        agent
            .compact_to_fit(4_000, Pressure::Hard, &mut |_| {})
            .await
            .unwrap();

        summary.assert_async().await;
        let bodies = seen.lock().unwrap();
        assert_eq!(bodies[0]["model"], "cheap-model");
        assert!(!bodies[0].to_string().contains("Pause the task"));
    }

    #[tokio::test]
    async fn run_turn_compacts_instead_of_erroring_when_over_budget() {
        // A streaming endpoint that returns a short final answer.
        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("all done"))
            .create_async()
            .await;

        // Seed a transcript with three big tool results — over a small window.
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "qwen3-8b");
        let big = "x".repeat(8000); // ~2000 tokens each
        for (i, _) in (0..3).enumerate() {
            store
                .append_message(&session, &ChatMessage::user(format!("q{i}")))
                .unwrap();
            store
                .append_message(
                    &session,
                    &ChatMessage::tool_result(format!("t{i}"), big.clone()),
                )
                .unwrap();
        }

        let client = OxenClient::new(server.url(), "key", "qwen3-8b");
        let config = AgentConfig {
            model: "qwen3-8b".into(),
            system_prompt: None,
            // Fits two of the three big tool results, not all three.
            context_window: Some(4500),
            response_reserve: Some(0),
            ..AgentConfig::default()
        };
        let mut agent =
            Agent::resume_from_store(client, ToolRegistry::new(), store, session, config).unwrap();

        let mut totals = Vec::new();
        let out = agent
            .run_turn("continue", |e| {
                if let AgentEvent::Compacted { total, .. } = e {
                    totals.push(*total);
                }
            })
            .await
            .expect("turn should compact and succeed, not error");

        assert_eq!(out, "all done");
        assert!(!totals.is_empty(), "a Compacted event should have fired");
        assert!(
            totals.iter().all(|t| *t == 1),
            "one request's stages are one compaction: {totals:?}"
        );
        assert_eq!(agent.compactions(), 1);
        // The oldest tool result was stubbed; the newest stays verbatim.
        let tool_texts: Vec<String> = agent
            .messages()
            .iter()
            .filter(|m| m.role == "tool")
            .filter_map(|m| m.content_text())
            .collect();
        assert!(tool_texts.first().unwrap().contains("elided"));
        assert!(tool_texts.last().unwrap().contains(&big));

        // The compact working set is durable: a cold resume must not inflate
        // the full verbatim transcript back into memory.
        let store = agent.store.clone();
        let session = agent.session_id().to_string();
        let config = agent.config.clone();
        drop(agent);
        let resumed = Agent::resume_from_store(
            OxenClient::new(server.url(), "key", "qwen3-8b"),
            ToolRegistry::new(),
            store,
            session,
            config,
        )
        .unwrap();
        let first_tool = resumed
            .messages()
            .iter()
            .find(|m| m.role == "tool")
            .and_then(ChatMessage::content_text)
            .unwrap();
        assert!(first_tool.contains("elided"));
    }
}
