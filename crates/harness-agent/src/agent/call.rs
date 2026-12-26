//! One model call: send the prepared request, stream the reply, and account
//! for what it cost.
//!
//! Everything here is per-call rather than per-turn — the turn loop
//! ([`super::turn`]) decides *what* to send and what to do with the answer;
//! this decides how a single request is made, retried, paid for, and logged.
//! Retry policy lives here too: transient provider failures back off and
//! retry, and a model that stays down hands the call to the next configured
//! fallback rather than ending the turn.

use harness_llm::stream::{AssembledMessage, StreamEvent};
use harness_llm::types::ChatMessage;
use harness_llm::{ChatRequest, ToolContinuation};
use std::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::error::AgentError;
use crate::event::AgentEvent;
use crate::throughput::ThroughputMeter;
use crate::{budget, cache};

use super::{Agent, CallOutcome};

/// Why a reply that streamed to a clean end is unusable anyway: the name of a
/// tool call whose arguments end mid-value. Only a genuine cut-off counts —
/// arguments that ended at the reply's own token limit are the model's to fix
/// (see `reply_truncated` in the turn), and arguments one bracket short are
/// healed there without a retry. A filter can cut through a tool argument
/// too. Let the turn report that decision without retrying the fragment.
fn cut_off_call(assembled: &AssembledMessage) -> Option<String> {
    if matches!(
        assembled.finish_reason.as_deref(),
        Some("length" | "max_tokens" | "content_filter")
    ) {
        return None;
    }
    assembled.tool_calls.iter().find_map(|call| {
        let err = call.function.parsed_arguments().err()?;
        let unfinished = err.classify() == serde_json::error::Category::Eof
            && super::repair::heal_json(&call.function.arguments).is_none();
        unfinished.then(|| {
            format!(
                "the reply ended before the `{}` call's arguments finished streaming",
                call.function.name
            )
        })
    })
}

fn emit_stream_event<F>(buffered: &mut Option<Vec<AgentEvent>>, event: AgentEvent, on_event: &mut F)
where
    F: FnMut(&AgentEvent),
{
    match buffered {
        Some(events) => events.push(event),
        None => on_event(&event),
    }
}

/// Whether this failure means a *local* model server has exited: a connect
/// failure (nothing listening) on a loopback endpoint. Retrying that only
/// burns the backoff against a closed port, so the call fails at once instead.
/// A remote endpoint that can't be reached is a network blip and still
/// retries.
fn is_dead_local_server(error: &harness_llm::LlmError, base_url: &str) -> bool {
    error.is_connect_failure() && harness_llm::is_loopback_base_url(base_url)
}

/// The error a call ends on when its local model server has exited. The
/// memory guard's reason is carried when the host supplied one, so the user
/// hears why the model stopped instead of a bare connection error.
fn local_server_gone(
    agent: &Agent,
    request: &ChatRequest,
    error: harness_llm::LlmError,
) -> AgentError {
    let reason = agent
        .config
        .local_stop_reason
        .as_ref()
        .and_then(|lookup| lookup.get(&request.model));
    AgentError::LocalServerGone {
        model: request.model.clone(),
        endpoint: agent.client.base_url().to_string(),
        reason,
        source: Box::new(error),
    }
}

/// The error a call ends on. After at least one retry it reports the full
/// picture (attempts, model, endpoint, last error) so the failure is
/// debuggable rather than a bare status code; a first-try failure — a
/// non-transient error, or a server asking for a longer wait than the
/// policy takes — surfaces as itself.
fn retries_exhausted(
    agent: &Agent,
    attempt: u32,
    request: &ChatRequest,
    error: harness_llm::LlmError,
) -> AgentError {
    if attempt > 1 {
        AgentError::RetriesExhausted {
            attempts: attempt,
            model: request.model.clone(),
            endpoint: agent.client.base_url().to_string(),
            source: Box::new(error),
        }
    } else {
        error.into()
    }
}

impl Agent {
    /// Send the prepared transcript and translate the streamed reply into
    /// [`AgentEvent`]s as they arrive.
    ///
    /// Transient failures (provider 5xx, rate limits, network blips) are
    /// retried with exponential backoff per [`AgentConfig::retry`], emitting
    /// [`AgentEvent::Retrying`] before each wait so the UI can show the hiccup.
    /// A stream that dies mid-reply retries too — nothing was persisted yet, so
    /// re-sending the same request is safe (the UI may show some text twice).
    /// Non-transient errors (auth, credits, bad request) fail immediately.
    ///
    /// [`AgentConfig::retry`]: crate::AgentConfig::retry
    pub(super) async fn stream_reply<F>(
        &self,
        outbound: Vec<ChatMessage>,
        tool_defs: &[serde_json::Value],
        continuation: &mut ToolContinuation,
        cancel: &CancellationToken,
        on_event: &mut F,
    ) -> Result<(AssembledMessage, CallOutcome, Vec<crate::rules::RuleHit>), AgentError>
    where
        F: FnMut(&AgentEvent),
    {
        // Held across the attempts: a lane backing off from a 429 keeps its
        // slot, which is the backing-off the provider asked for.
        let _slot = self.tree_call_slot(cancel).await?;
        // Prompt-cache breakpoints on the growing tip (see [`crate::cache`]).
        // Empty (a plain request) when the mode/model opts out.
        let anchors = self
            .config
            .prompt_cache
            .anchors_for(&self.config.model, &outbound);
        let mut request = ChatRequest::new(&self.config.model, outbound)
            .with_tools(tool_defs.to_vec())
            .max_tokens(self.config.effective_response_reserve())
            .streaming(true)
            .with_service_tier(self.config.service_tier.clone())
            .with_reasoning_effort(self.config.reasoning_effort.clone())
            .with_cache_anchors(anchors);
        request.continuation = continuation.clone();
        let reasoning_estimated = request.replayed_reasoning_chars();

        let retry = self.config.retry.clone();
        let started = std::time::Instant::now();
        let mut attempt: u32 = 1;
        // The attempt budget on the current model, fixed by its first
        // transient failure (a blip's or a rate limit's); reset on fallback.
        let mut budget: Option<u32> = None;
        // How far down `retry.fallback_models` this call has walked.
        let mut fallbacks = retry.fallback_models.iter();
        loop {
            // A rule that matches abandons the response through this token, a
            // child of the turn's — so a rule interrupt and a user stop both
            // end the stream, and the turn's own cancellation still reaches it.
            let rule_stop = cancel.child_token();
            let mut watcher = self.rule_history.watcher(&self.rules);
            // Once an interrupt-capable rule is eligible, live presentation
            // waits until the call is accepted. If the rule fires, the rejected
            // prose/tool preview is simply never emitted; every host therefore
            // sees only the corrected round without needing a rewind protocol.
            // Thinking is the exception and goes out live, because no rule reads it.
            // A rejected reply's thinking stays on screen.
            let mut buffered_events = watcher.can_interrupt().then(Vec::new);
            let mut thinking_open = false;
            // Speed readings are chrome, not content: they go out live even
            // while a rule holds the content back.
            let chars_per_token = crate::throughput::learned_chars_per_token(
                self.output_chars_per_token.as_ref(),
                &request.model,
            );
            let mut meter = ThroughputMeter::start(&request.model, chars_per_token, Instant::now());
            let mut reasoning = continuation.capture(&request.model);
            let result = self
                .client
                .stream_chat(&request, &rule_stop, |event| {
                    let generated = match event {
                        StreamEvent::Token(t) | StreamEvent::Reasoning(t) => t.as_str(),
                        StreamEvent::ToolCallDelta { arguments, .. } => arguments.as_str(),
                        StreamEvent::ToolCallStart { .. } | StreamEvent::Done { .. } => "",
                    };
                    if let Some(reading) = meter.observe(generated, Instant::now()) {
                        on_event(&AgentEvent::Throughput(reading));
                    }
                    // What follows a thought is held back.
                    // This newline is how the host learns that the thought has ended.
                    if !matches!(event, StreamEvent::Reasoning(_))
                        && std::mem::take(&mut thinking_open)
                    {
                        on_event(&AgentEvent::Reasoning("\n".into()));
                    }
                    match event {
                        StreamEvent::Token(t) => {
                            if watcher.observe(crate::rules::Scope::Text, t) {
                                rule_stop.cancel();
                            }
                            let event = AgentEvent::Token(t.clone());
                            emit_stream_event(&mut buffered_events, event, on_event);
                        }
                        StreamEvent::ToolCallStart { index, name } => {
                            let event = AgentEvent::ToolPending {
                                index: *index,
                                name: name.clone(),
                            };
                            emit_stream_event(&mut buffered_events, event, on_event);
                        }
                        StreamEvent::ToolCallDelta {
                            index,
                            name,
                            arguments,
                        } => {
                            if watcher.observe(crate::rules::Scope::ToolArguments, arguments) {
                                rule_stop.cancel();
                            }
                            let event = AgentEvent::ToolDelta {
                                index: *index,
                                name: name.clone(),
                                delta: arguments.clone(),
                            };
                            emit_stream_event(&mut buffered_events, event, on_event);
                        }
                        StreamEvent::Reasoning(t) => {
                            reasoning.append(t);
                            thinking_open = buffered_events.is_some();
                            on_event(&AgentEvent::Reasoning(t.clone()));
                        }
                        StreamEvent::Done { .. } => {}
                    }
                })
                .await;
            // Every attempt that generated something gets its final reading
            // — a retried one too, so a live readout never freezes mid-climb.
            let reported = result
                .as_ref()
                .ok()
                .and_then(|a| a.usage.as_ref())
                .map(|u| u.completion_tokens as usize);
            let final_reading = meter.finish(reported);
            if let Some(reading) = &final_reading {
                on_event(&AgentEvent::Throughput(reading.clone()));
            }
            let hits = watcher.hits();
            let interrupted = hits.iter().any(|hit| hit.interrupt);
            if let Some(events) = buffered_events.filter(|_| !interrupted) {
                for event in events {
                    on_event(&event);
                }
            }
            // A reply the stream called finished can still be cut off: a proxy
            // that hits its upstream timeout mid tool call ends the stream
            // cleanly (finish reason, `[DONE]`, no usage), leaving a call whose
            // arguments stop mid-value. That's the same transient failure as a
            // dropped connection — retry it rather than bounce the fragment
            // to the model, which costs a whole round and reads as its own
            // mistake. A stop (user or rule) keeps whatever assembled.
            let result = match result {
                Ok(assembled) if !rule_stop.is_cancelled() => match cut_off_call(&assembled) {
                    Some(reason) => Err(harness_llm::LlmError::Stream(reason)),
                    None => Ok(assembled),
                },
                other => other,
            };

            match result {
                Ok(assembled) => {
                    if !rule_stop.is_cancelled() {
                        if let Some(call) = assembled.tool_calls.first() {
                            continuation.remember(&call.id, reasoning);
                        }
                    }
                    let outcome = CallOutcome {
                        model: Some(request.model.clone()),
                        service_tier: harness_core::billed_tier(
                            request.service_tier.as_deref(),
                            assembled.service_tier.as_deref(),
                        ),
                        latency_ms: Some(started.elapsed().as_millis() as u64),
                        retries: attempt - 1,
                        throughput: final_reading,
                        generated_chars: meter.generated_chars(),
                        reasoning_estimated,
                        reasoning_sent: assembled.replayed_reasoning_chars,
                        ..CallOutcome::default()
                    };
                    return Ok((assembled, outcome, hits));
                }
                Err(e) if e.is_transient() => {
                    // A local model server that has exited (the memory guard
                    // stopped it, or it crashed) refuses connections on its
                    // port. Retrying cannot bring it back: the backoff would
                    // just knock on a closed port until the budget ran out,
                    // burying the real reason under "error sending request".
                    // Skip the wait, so the failure surfaces at once.
                    let local_gone = is_dead_local_server(&e, self.client.base_url());
                    // The budget is fixed by the first failure on this model:
                    // a run of 502s that turns into a 429 keeps the blip
                    // budget it announced, so "attempt N of M" never flips
                    // mid-sequence and never exhausts early.
                    let max_attempts = *budget.get_or_insert_with(|| retry.attempts_for(&e));
                    // A 429 waits on the server's schedule (its Retry-After
                    // when sent — exactly, never shortened — or a longer
                    // doubling floor otherwise) and gets more tries than a
                    // blip; computed waits are jittered so N lanes limited at
                    // once don't all knock again in unison. No wait means the
                    // retries are done: the budget is spent, or the server
                    // asked for a longer nap than the policy will take.
                    let wait = (!local_gone && attempt < max_attempts)
                        .then(|| retry.wait_after(attempt, &e))
                        .flatten();
                    let Some(delay) = wait else {
                        // Retries on this model are spent but another model
                        // is configured: a provider having a bad minute
                        // shouldn't end the turn. Switch and start its
                        // attempt budget fresh, with no backoff — a different
                        // endpoint is a fresh chance, not a repeat of the one
                        // that just failed.
                        let Some(next) = fallbacks.next().cloned() else {
                            return Err(if local_gone {
                                local_server_gone(self, &request, e)
                            } else {
                                retries_exhausted(self, attempt, &request, e)
                            });
                        };
                        crate::errlog::record(
                            self.config.error_log.as_deref(),
                            "model_fallback",
                            serde_json::json!({
                                "session": self.session_id(),
                                "from": request.model.as_str(),
                                "to": next,
                                "attempts": attempt,
                                "error": e.to_string(),
                            }),
                        );
                        on_event(&AgentEvent::Retrying {
                            attempt,
                            max_attempts,
                            delay_ms: 0,
                            error: e.to_string(),
                            switching_to: Some(next.clone()),
                            model: request.model.clone(),
                            endpoint: self.client.base_url().to_string(),
                            status: e.status(),
                            detail: e.detail(),
                        });
                        // Cache breakpoints are per model family, so re-derive
                        // them for the model actually about to be called.
                        request.cache_anchors = self
                            .config
                            .prompt_cache
                            .anchors_for(&next, &request.messages);
                        request.model = next;
                        // The tier was the session model's; the fallback may
                        // not offer it.
                        request.service_tier = None;
                        attempt = 1;
                        budget = None;
                        continue;
                    };
                    crate::errlog::record(
                        self.config.error_log.as_deref(),
                        "retrying",
                        serde_json::json!({
                            "session": self.session_id(),
                            "model": request.model.as_str(),
                            "endpoint": self.client.base_url(),
                            "attempt": attempt,
                            "max_attempts": max_attempts,
                            "delay_ms": delay.as_millis() as u64,
                            "retry_after_ms": e.retry_after().map(|d| d.as_millis() as u64),
                            "error": e.to_string(),
                            "status": e.status(),
                            "detail": e.detail(),
                        }),
                    );
                    on_event(&AgentEvent::Retrying {
                        attempt,
                        max_attempts,
                        delay_ms: delay.as_millis() as u64,
                        error: e.to_string(),
                        switching_to: None,
                        model: request.model.clone(),
                        endpoint: self.client.base_url().to_string(),
                        status: e.status(),
                        detail: e.detail(),
                    });
                    // A stop during the backoff wait ends the turn like any
                    // other cancellation: quietly, with nothing assembled.
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            return Ok((
                                AssembledMessage::default(),
                                CallOutcome::default(),
                                Vec::new(),
                            ))
                        }
                        _ = tokio::time::sleep(delay) => {}
                    }
                    attempt += 1;
                }
                Err(e) => return Err(retries_exhausted(self, attempt, &request, e)),
            }
        }
    }

    /// Fold one model round's usage into the running totals: recalibrate the
    /// client-side estimate against the endpoint's real prompt size (so the next
    /// budget check tracks reality), then add this round's prompt + generated
    /// tokens — preferring the endpoint's reported counts, falling back to the
    /// calibrated estimate when it doesn't report any. Returns the outcome
    /// enriched with the call's cache-read/write split for the request log.
    pub(super) fn account_for_usage(
        &mut self,
        assembled: &AssembledMessage,
        raw_prompt_tokens: usize,
        prompt_tokens: usize,
        mut outcome: CallOutcome,
    ) -> CallOutcome {
        self.note_dropped_effort(assembled, outcome.model_or(&self.config.model), "turn");
        let (raw_prompt_tokens, prompt_tokens) =
            if outcome.reasoning_sent == outcome.reasoning_estimated {
                (raw_prompt_tokens, prompt_tokens)
            } else {
                let raw = raw_prompt_tokens
                    .saturating_sub(budget::estimate_tokens_for_chars(
                        outcome.reasoning_estimated,
                    ))
                    .saturating_add(budget::estimate_tokens_for_chars(outcome.reasoning_sent));
                (raw, self.calibrated(raw))
            };
        if let Some(usage) = &assembled.usage {
            // Calibrate against the full prompt the provider processed (see
            // [`budget::reported_full_prompt`] for the two counting styles).
            // Some endpoints additionally *hide* cached tokens entirely
            // (hub.oxen.ai returns prompt_tokens: 3 for a fully-cached
            // 4K-token prompt, with the cache fields stripped) — calibrating
            // on such a report would collapse the estimate and disable
            // compaction, so a report far below the estimate is ignored.
            let reported_full = budget::reported_full_prompt(usage);
            if reported_full > 0 && raw_prompt_tokens > 0 {
                let ratio = reported_full as f64 / raw_prompt_tokens as f64;
                if ratio >= 0.5 {
                    self.token_ratio = ratio;
                }
            }
            outcome.cached_prompt_tokens = usage.cached_prompt_tokens() as usize;
            outcome.cache_write_tokens = usage.cache_write_tokens() as usize;
        }
        let (prompt_delta, completion_delta) = budget::split_usage(assembled, prompt_tokens);
        self.prompt_tokens_used += prompt_delta;
        self.completion_tokens_used += completion_delta;
        self.tokens_used += prompt_delta + completion_delta;
        if let Some(reading) = &outcome.throughput {
            if let Some(ratio) =
                crate::throughput::measured_chars_per_token(reading, outcome.generated_chars)
            {
                self.output_chars_per_token = Some((reading.model.clone(), ratio));
            }
            // A call too short to time (a quick tool call, a one-line
            // answer) would blank the idle readout; the last timed one stands.
            if reading.tokens_per_sec().is_some()
                && reading.supersedes(self.last_throughput.as_ref())
            {
                self.last_throughput = Some(reading.clone());
            }
        }
        self.cached_prompt_tokens_used += outcome.cached_prompt_tokens;
        self.cache_write_tokens_used += outcome.cache_write_tokens;
        let answered_by = outcome.billing_key(&self.config.model);
        outcome.request_id = super::new_request_id();
        outcome.requested_model = Some(self.config.model.clone());
        self.record_usage_event(
            &answered_by,
            prompt_delta,
            completion_delta,
            "turn",
            &outcome,
        );
        outcome
    }

    /// Append one entry to the developer request log (when configured): the
    /// call's size, how its prefix relates to the previous request (the cache
    /// diagnostic), and what the provider actually reported. Best-effort.
    pub(super) fn log_request(
        &self,
        est_prompt_tokens: usize,
        message_count: usize,
        assembled: &AssembledMessage,
        outcome: &CallOutcome,
        prefix_diff: cache::PrefixDiff,
        tools_changed: bool,
    ) {
        let Some(path) = self.config.request_log.as_deref() else {
            return;
        };
        let (prefix, detail) = match prefix_diff {
            cache::PrefixDiff::First => ("first", serde_json::Value::Null),
            cache::PrefixDiff::AppendOnly { shared } => (
                "append_only",
                serde_json::json!({ "shared_messages": shared }),
            ),
            cache::PrefixDiff::Diverged { at } => (
                "diverged",
                serde_json::json!({ "first_changed_message": at }),
            ),
        };
        let usage = assembled.usage.as_ref();
        let prompt = usage.map_or(0, budget::reported_full_prompt);
        let cache_hit_ratio = if prompt > 0 {
            outcome.cached_prompt_tokens as f64 / prompt as f64
        } else {
            0.0
        };
        crate::errlog::record(
            Some(path),
            "model_request",
            serde_json::json!({
                "session": self.session_id(),
                "request_id": outcome.request_id,
                "lineup": self.config.usage_tags.lineup,
                "stage": self.config.usage_tags.stage,
                "model": outcome.model_or(&self.config.model),
                "requested_model": self.config.model,
                "kind": "turn",
                "messages": message_count,
                "est_prompt_tokens": est_prompt_tokens,
                "prefix": prefix,
                "prefix_detail": detail,
                "prefix_operation": self.cache_state.operation,
                "idle_ms": self.cache_state.gap.map(|gap|gap.as_millis()),
                "cache_ttl_ms":self.cache_state.ttl(self.config.prompt_cache_ttl).as_millis(),
                "tools_changed": tools_changed,
                "latency_ms": outcome.latency_ms,
                "retries": outcome.retries,
                "finish_reason": assembled.finish_reason,
                "saw_reasoning": assembled.saw_reasoning,
                "answer_bytes": assembled.content.len(),
                "tool_calls": assembled.tool_calls.len(),
                "service_tier": assembled.service_tier,
                "reasoning_effort": (!assembled.reasoning_effort_dropped)
                    .then_some(self.config.reasoning_effort.as_deref())
                    .flatten(),
                "usage": usage.map(|u| serde_json::json!({
                    "prompt_tokens": u.prompt_tokens,
                    "full_prompt_tokens": prompt,
                    "completion_tokens": u.completion_tokens,
                    "reasoning_tokens": u.reasoning_tokens(),
                    "non_reasoning_tokens": u.reasoning_tokens().and_then(|n| u.completion_tokens.checked_sub(n)),
                    "cached_prompt_tokens": u.cached_prompt_tokens(),
                    "cache_write_tokens": u.cache_write_tokens(),
                })),
                "cache_hit_ratio": (cache_hit_ratio * 1000.0).round() / 1000.0,
            }),
        );
    }
}

/// A stable machine-readable tag for an [`AgentError`] variant, so the error
/// log can be filtered (`jq 'select(.kind == "retries_exhausted")'`) without
/// parsing display strings.
pub(super) fn error_kind(e: &AgentError) -> &'static str {
    match e {
        AgentError::Llm(_) => "llm",
        AgentError::Tool(_) => "tool",
        AgentError::History(_) => "history",
        AgentError::Io(_) => "io",
        AgentError::Attachment(_) => "attachment",
        AgentError::Json(_) => "json",
        AgentError::Checkpoint(_) => "checkpoint",
        AgentError::AttachmentsTooLarge { .. } => "attachments_too_large",
        AgentError::ContextWindowExceeded { .. } => "context_window_exceeded",
        AgentError::RetriesExhausted { .. } => "retries_exhausted",
        AgentError::LocalServerGone { .. } => "local_server_gone",
        AgentError::ModelUnavailable { .. } => "model_unavailable",
        AgentError::TimedOut { .. } => "timed_out",
        AgentError::ContentFiltered { .. } => "content_filter",
        AgentError::EmptyReply { .. } => "empty_reply",
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use harness_llm::{LlmError, OxenClient};
    use harness_store::HistoryStore;
    use harness_tools::ToolRegistry;

    use crate::agent::call::is_dead_local_server;
    use crate::test_support::{
        fast_retry, retry_test_agent, sse_prose, sse_snap_call, test_session,
    };
    use crate::{Agent, AgentConfig, AgentError, AgentEvent, RetryPolicy};

    #[tokio::test]
    async fn a_dead_local_server_fails_at_once_instead_of_retrying_a_closed_port() {
        // Nothing listens on this port: the shape of a llama-server the memory
        // guard stopped, or one that crashed. Retrying cannot bring it back,
        // so the call must fail on the first attempt with no backoff, and say
        // the server is gone rather than "error sending request".
        let mut agent = retry_test_agent("http://127.0.0.1:1".to_string(), fast_retry(4));
        let mut retries = 0;
        let err = agent
            .run_turn("hello", |e| {
                if matches!(e, AgentEvent::Retrying { .. }) {
                    retries += 1;
                }
            })
            .await
            .expect_err("a dead local server ends the turn");
        assert_eq!(retries, 0, "no backoff against a closed port");
        assert!(
            matches!(err, AgentError::LocalServerGone { .. }),
            "got: {err:?}"
        );
        assert!(err.to_string().contains("no longer running"), "{err}");
    }

    #[tokio::test]
    async fn a_dead_local_server_carries_the_memory_guards_reason() {
        let mut agent = retry_test_agent("http://127.0.0.1:1".to_string(), fast_retry(4));
        agent.config.local_stop_reason = Some(crate::LocalStopReason::new(|model| {
            (model == "claude-opus-4-8").then(|| {
                "Stopped it to protect your computer: macOS is under memory pressure".to_string()
            })
        }));
        let err = agent
            .run_turn("hello", |_| {})
            .await
            .expect_err("a dead local server ends the turn");
        let message = err.to_string();
        assert!(
            message.contains("under memory pressure"),
            "the guard's reason is the headline, got: {message}"
        );
    }

    #[tokio::test]
    async fn a_remote_endpoint_refusing_a_connection_still_retries() {
        // A cloud endpoint that can't be reached is a network blip, not a dead
        // local server: it keeps the normal backoff budget. The decision is
        // tested directly — a real connect to an unroutable address would hang
        // on the OS timeout for minutes.
        let refused = connect_failure().await;
        assert!(!is_dead_local_server(
            &refused,
            "https://hub.oxen.ai/api/ai"
        ));
        assert!(is_dead_local_server(&refused, "http://127.0.0.1:61514/v1"));
        assert!(is_dead_local_server(&refused, "http://localhost:8080/v1"));
        // An answered request is not a dead server, whatever the endpoint.
        let answered = harness_llm::LlmError::api(502, "boom");
        assert!(!is_dead_local_server(
            &answered,
            "http://127.0.0.1:61514/v1"
        ));
    }

    /// A connect failure: nothing listening on the port.
    async fn connect_failure() -> harness_llm::LlmError {
        use harness_llm::ChatRequest;
        let client = OxenClient::new("http://127.0.0.1:1", "key", "claude-opus-4-8");
        let req = ChatRequest::new(
            "claude-opus-4-8",
            vec![harness_llm::ChatMessage::user("hi")],
        );
        client
            .stream_chat(&req, &tokio_util::sync::CancellationToken::new(), |_| {})
            .await
            .expect_err("nothing listens on port 1")
    }

    #[tokio::test]
    async fn transient_provider_errors_are_retried_until_the_call_lands() {
        let mut server = mockito::Server::new_async().await;
        // Mockito serves the first matching mock that hasn't met its expected
        // hits: the 502 mock absorbs the first two calls, then the SSE mock
        // answers the third — a provider that hiccups twice and recovers.
        let bad = server
            .mock("POST", "/chat/completions")
            .with_status(502)
            .with_body(r#"{"error":{"title":"The model provider returned an error."}}"#)
            .expect(2)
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

        let mut agent = retry_test_agent(server.url(), fast_retry(4));
        let mut retries = Vec::new();
        let mut details = Vec::new();
        let out = agent
            .run_turn("hello", |e| {
                if let AgentEvent::Retrying {
                    attempt,
                    max_attempts,
                    error,
                    model,
                    endpoint,
                    status,
                    detail,
                    ..
                } = e
                {
                    retries.push((*attempt, *max_attempts, error.clone()));
                    details.push((model.clone(), endpoint.clone(), *status, detail.clone()));
                }
            })
            .await
            .expect("the turn should survive two 502s and finish");

        assert_eq!(out, "recovered");
        // One Retrying event per failed attempt, numbered and carrying the error.
        assert_eq!(retries.len(), 2);
        assert_eq!((retries[0].0, retries[0].1), (1, 4));
        assert_eq!((retries[1].0, retries[1].1), (2, 4));
        assert!(retries[0].2.contains("502"), "event should carry the error");
        // …plus where it happened and what the provider actually said, so a
        // UI can offer the raw response behind the one-line notice.
        let (model, endpoint, status, detail) = &details[0];
        assert_eq!(model, "claude-opus-4-8");
        assert_eq!(endpoint, &server.url());
        assert_eq!(*status, Some(502));
        assert_eq!(
            detail.as_deref(),
            Some(r#"{"error":{"title":"The model provider returned an error."}}"#)
        );
        bad.assert_async().await;
        good.assert_async().await;
    }

    #[tokio::test]
    async fn a_model_that_stays_down_falls_back_instead_of_failing_the_turn() {
        let mut server = mockito::Server::new_async().await;
        // Two mocks keyed on the model in the request body: the session model
        // is having a bad day, the fallback is healthy.
        let down = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("claude-opus-4-8".into()))
            .with_status(503)
            .with_body(r#"{"error":{"title":"The model provider returned an error."}}"#)
            .expect(2)
            .create_async()
            .await;
        let healthy = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("backup-model".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("answered by the backup"))
            .expect(1)
            .create_async()
            .await;

        let retry = RetryPolicy {
            fallback_models: vec!["backup-model".to_string()],
            ..fast_retry(2)
        };
        let mut agent = retry_test_agent(server.url(), retry);
        let mut switches = Vec::new();
        let out = agent
            .run_turn("hello", |e| {
                if let AgentEvent::Retrying {
                    switching_to: Some(model),
                    ..
                } = e
                {
                    switches.push(model.clone());
                }
            })
            .await
            .expect("the fallback model should carry the turn");

        assert_eq!(out, "answered by the backup");
        assert_eq!(switches, vec!["backup-model".to_string()]);
        down.assert_async().await;
        healthy.assert_async().await;
    }

    #[tokio::test]
    async fn fallback_usage_and_request_logs_name_the_model_that_answered() {
        let mut server = mockito::Server::new_async().await;
        let down = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("claude-opus-4-8".into()))
            .with_status(503)
            .with_body(r#"{"error":{"title":"provider down"}}"#)
            .expect(1)
            .create_async()
            .await;
        let healthy = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("backup-model".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("backup answer"))
            .expect(1)
            .create_async()
            .await;

        let dir = tempfile::tempdir().unwrap();
        let request_log = dir.path().join("requests.jsonl");
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let mut agent = Agent::new(
            client,
            ToolRegistry::new(),
            store.clone(),
            session,
            AgentConfig {
                system_prompt: None,
                retry: RetryPolicy {
                    fallback_models: vec!["backup-model".into()],
                    ..fast_retry(1)
                },
                request_log: Some(request_log.clone()),
                ..AgentConfig::default()
            },
        )
        .unwrap();

        assert_eq!(
            agent.run_turn("hello", |_| {}).await.unwrap(),
            "backup answer"
        );
        let usage = store.model_usage_breakdown().unwrap();
        assert_eq!(usage.len(), 1, "{usage:?}");
        assert_eq!(usage[0].model, "backup-model");
        let logged: serde_json::Value =
            serde_json::from_str(std::fs::read_to_string(request_log).unwrap().trim()).unwrap();
        assert_eq!(logged["model"], "backup-model");
        down.assert_async().await;
        healthy.assert_async().await;
    }

    #[tokio::test]
    async fn a_ledger_row_says_which_stage_spent_what_and_joins_the_request_log() {
        let mut server = mockito::Server::new_async().await;
        let _down = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("claude-opus-4-8".into()))
            .with_status(503)
            .with_body(r#"{"error":{"title":"provider down"}}"#)
            .create_async()
            .await;
        let _healthy = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("backup-model".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("backup answer"))
            .create_async()
            .await;
        let dir = tempfile::tempdir().unwrap();
        let request_log = dir.path().join("requests.jsonl");
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let mut agent = Agent::new(
            OxenClient::new(server.url(), "key", "claude-opus-4-8"),
            ToolRegistry::new(),
            store.clone(),
            session.clone(),
            AgentConfig {
                system_prompt: None,
                retry: RetryPolicy {
                    fallback_models: vec!["backup-model".into()],
                    ..fast_retry(1)
                },
                request_log: Some(request_log.clone()),
                usage_tags: crate::UsageTags {
                    lineup: "frugal".into(),
                    stage: "implement".into(),
                },
                // Only the model that answered has a rate: the row must be
                // priced as that model, not as the one that was asked for.
                price_book: Some(crate::PriceBook::new(|key| {
                    (key == "backup-model").then_some(harness_core::pricing::ModelPricing {
                        input_cost_per_token: 0.000_001,
                        output_cost_per_token: 0.000_002,
                        cached_input_cost_per_token: None,
                    })
                })),
                ..AgentConfig::default()
            },
        )
        .unwrap();
        agent.run_turn("hello", |_| {}).await.unwrap();

        let calls = store
            .usage_calls(&harness_store::UsageFilter::default())
            .unwrap();
        assert_eq!(calls.len(), 1, "{calls:?}");
        let call = &calls[0];
        assert_eq!(
            (
                call.lineup.as_str(),
                call.stage.as_str(),
                call.kind.as_str()
            ),
            ("frugal", "implement", "turn")
        );
        assert_eq!(call.session_id, session);
        assert_eq!(call.model, "backup-model");
        assert_eq!(call.requested_model, "claude-opus-4-8");
        assert!(call.turn_seq.is_some());
        // The row carries the seq of the user message that started the turn,
        // not of whatever message the turn persisted last.
        assert_eq!(call.turn_seq, agent.turn_seq);
        let persisted = store.messages(&session).unwrap().len() as i64;
        assert!(
            call.turn_seq.unwrap() < persisted - 1,
            "the reply was persisted after the turn's first message"
        );
        let expected =
            call.prompt_tokens as f64 * 0.000_001 + call.completion_tokens as f64 * 0.000_002;
        assert_eq!(
            call.cost_nanos,
            Some(harness_core::pricing::usd_to_nanos(expected))
        );
        assert_eq!(call.output_rate, Some(0.000_002));

        let logged: serde_json::Value =
            serde_json::from_str(std::fs::read_to_string(request_log).unwrap().trim()).unwrap();
        assert!(call.request_id.starts_with("req-"), "{}", call.request_id);
        assert_eq!(logged["request_id"], call.request_id.as_str());
        assert_eq!(logged["stage"], "implement");
        assert_eq!(logged["requested_model"], "claude-opus-4-8");
    }

    #[tokio::test]
    async fn a_stage_side_agent_calls_its_own_endpoint_and_is_ledgered_under_the_stage() {
        let mut chat_server = mockito::Server::new_async().await;
        let chat_calls = chat_server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("from the chat endpoint"))
            .expect(0)
            .create_async()
            .await;
        let mut review_server = mockito::Server::new_async().await;
        let review_calls = review_server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::AllOf(vec![
                mockito::Matcher::Regex(r#""model":"reviewer""#.into()),
                mockito::Matcher::Regex(r#""reasoning_effort":"medium""#.into()),
            ]))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("looks wrong on line 3"))
            .expect(1)
            .create_async()
            .await;
        let review_url = review_server.url();
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "coder");
        let agent = Agent::new(
            OxenClient::new(chat_server.url(), "key", "coder"),
            ToolRegistry::new(),
            store.clone(),
            session.clone(),
            AgentConfig {
                system_prompt: None,
                model: "coder".into(),
                usage_tags: crate::UsageTags {
                    lineup: "frugal".into(),
                    stage: "implement".into(),
                },
                endpoints: Some(crate::Endpoints::new(move |model| {
                    (model == "reviewer").then(|| crate::ModelEndpoint {
                        client: Some(OxenClient::new(review_url.clone(), "key", "reviewer")),
                        context_window: Some(50_000),
                        max_output_tokens: None,
                        accepts_images: Some(false),
                        unavailable: None,
                    })
                })),
                ..AgentConfig::default()
            },
        )
        .unwrap();

        let mut reviewer = agent
            .side_agent_for(&crate::StageModel {
                stage: "review".into(),
                model: "reviewer".into(),
                effort: Some("medium".into()),
                tier: None,
            })
            .unwrap();
        assert_eq!(
            reviewer.run_turn("review this", |_| {}).await.unwrap(),
            "looks wrong on line 3"
        );
        review_calls.assert_async().await;
        chat_calls.assert_async().await;

        // The reviewer's spend lands on the chat, under the review stage.
        let calls = store
            .usage_calls(&harness_store::UsageFilter {
                tree: Some(&session),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].model, "reviewer");
        assert_eq!(
            (calls[0].lineup.as_str(), calls[0].stage.as_str()),
            ("frugal", "review")
        );
    }

    #[tokio::test]
    async fn entering_a_stage_changes_effort_tier_and_where_spend_is_ledgered() {
        let mut server = mockito::Server::new_async().await;
        let planned = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::AllOf(vec![
                mockito::Matcher::Regex(r#""reasoning_effort":"high""#.into()),
                mockito::Matcher::Regex(r#""service_tier":"ultrafast""#.into()),
            ]))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("the plan"))
            .expect(1)
            .create_async()
            .await;
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "planner");
        let mut agent = Agent::new(
            OxenClient::new(server.url(), "key", "planner"),
            ToolRegistry::new(),
            store.clone(),
            session,
            AgentConfig {
                system_prompt: None,
                model: "planner".into(),
                ..AgentConfig::default()
            },
        )
        .unwrap();
        agent.enter_stage(
            "frugal",
            &crate::StageModel {
                stage: "plan".into(),
                model: "planner".into(),
                effort: Some("high".into()),
                tier: Some("ultrafast".into()),
            },
        );
        agent.run_turn("plan it", |_| {}).await.unwrap();
        planned.assert_async().await;
        let calls = store
            .usage_calls(&harness_store::UsageFilter::default())
            .unwrap();
        assert_eq!(
            (calls[0].lineup.as_str(), calls[0].stage.as_str()),
            ("frugal", "plan")
        );
        assert_eq!(calls[0].model, "planner@ultrafast");

        // Leaving the lineup clears all three.
        agent.leave_lineup();
        assert_eq!(agent.usage_tags(), &crate::UsageTags::default());
        assert_eq!(agent.service_tier(), None);
    }

    #[tokio::test]
    async fn a_call_with_no_known_rate_is_ledgered_unpriced_not_free() {
        let mut server = mockito::Server::new_async().await;
        let _reply = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("ok"))
            .create_async()
            .await;
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "mystery-model");
        let mut agent = Agent::new(
            OxenClient::new(server.url(), "key", "mystery-model"),
            ToolRegistry::new(),
            store.clone(),
            session,
            AgentConfig {
                system_prompt: None,
                model: "mystery-model".into(),
                price_book: Some(crate::PriceBook::new(|_| None)),
                ..AgentConfig::default()
            },
        )
        .unwrap();
        agent.run_turn("hello", |_| {}).await.unwrap();
        let calls = store
            .usage_calls(&harness_store::UsageFilter::default())
            .unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].cost_nanos, None);
        assert_eq!(
            (calls[0].lineup.as_str(), calls[0].stage.as_str()),
            ("", "")
        );
    }

    #[tokio::test]
    async fn a_usage_row_that_cannot_be_written_is_reported_not_dropped() {
        let mut server = mockito::Server::new_async().await;
        let _reply = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("ok"))
            .create_async()
            .await;
        let dir = tempfile::tempdir().unwrap();
        let error_log = dir.path().join("errors.jsonl");
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let mut agent = Agent::new(
            OxenClient::new(server.url(), "key", "claude-opus-4-8"),
            ToolRegistry::new(),
            store.clone(),
            session.clone(),
            AgentConfig {
                system_prompt: None,
                error_log: Some(error_log.clone()),
                ..AgentConfig::default()
            },
        )
        .unwrap();
        store.break_usage_ledger().unwrap();

        // The turn itself still succeeds: a broken meter must not cost the
        // user their reply.
        assert_eq!(agent.run_turn("hello", |_| {}).await.unwrap(), "ok");
        assert_eq!(store.usage_write_failures(), 1);
        let logged: Vec<serde_json::Value> = std::fs::read_to_string(error_log)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let lost = logged
            .iter()
            .find(|entry| entry["event"] == "usage_ledger_write_failed")
            .expect("the lost row is in the developer log");
        assert_eq!(lost["session"], session.as_str());
        assert_eq!(lost["model"], "claude-opus-4-8");
        assert!(lost["prompt_tokens"].as_u64().unwrap() > 0);
    }

    #[tokio::test]
    async fn a_call_is_ledgered_on_the_tier_the_endpoint_says_it_served() {
        // Asked for ultrafast on a model the hub can't run that way: the hub
        // serves (and bills) the default tier and says so on its chunks.
        let mut server = mockito::Server::new_async().await;
        let body = [
            r#"{"choices":[{"index":0,"delta":{"content":"hi"}}],"service_tier":"default"}"#,
            r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"service_tier":"default"}"#,
            r#"{"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":2},"service_tier":"default"}"#,
        ]
        .iter()
        .map(|chunk| format!("data: {chunk}\n\n"))
        .collect::<String>()
            + "data: [DONE]\n\n";
        let reply = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex(
                r#""service_tier":"ultrafast""#.into(),
            ))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(body)
            .expect(1)
            .create_async()
            .await;
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "gpt-6-1-terra");
        let client = OxenClient::new(server.url(), "key", "gpt-6-1-terra");
        let mut agent = Agent::new(
            client,
            ToolRegistry::new(),
            store.clone(),
            session,
            AgentConfig {
                model: "gpt-6-1-terra".into(),
                system_prompt: None,
                ..AgentConfig::default()
            },
        )
        .unwrap();
        agent.set_service_tier(Some("ultrafast".into()));
        assert_eq!(agent.run_turn("hello", |_| {}).await.unwrap(), "hi");
        reply.assert_async().await;
        let models: Vec<String> = store
            .model_usage_breakdown()
            .unwrap()
            .into_iter()
            .map(|u| u.model)
            .collect();
        assert_eq!(
            models,
            vec!["gpt-6-1-terra".to_string()],
            "billed at the base rates"
        );
    }

    #[tokio::test]
    async fn a_service_tier_rides_session_model_calls_and_is_ledgered_under_its_key() {
        let mut server = mockito::Server::new_async().await;
        // The session model (asked for ultrafast) is down; the fallback must
        // be asked without the tier, which it may not offer.
        let down = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::AllOf(vec![
                mockito::Matcher::Regex("gpt-6-1-sol".into()),
                mockito::Matcher::Regex(r#""service_tier":"ultrafast""#.into()),
            ]))
            .with_status(503)
            .with_body(r#"{"error":{"title":"provider down"}}"#)
            .expect(1)
            .create_async()
            .await;
        let fallback = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("backup-model".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("backup answer"))
            .expect(1)
            .create_async()
            .await;

        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "gpt-6-1-sol");
        let client = OxenClient::new(server.url(), "key", "gpt-6-1-sol");
        let mut agent = Agent::new(
            client,
            ToolRegistry::new(),
            store.clone(),
            session,
            AgentConfig {
                model: "gpt-6-1-sol".into(),
                system_prompt: None,
                retry: RetryPolicy {
                    fallback_models: vec!["backup-model".into()],
                    ..fast_retry(1)
                },
                ..AgentConfig::default()
            },
        )
        .unwrap();
        agent.set_service_tier(Some("ultrafast".into()));
        assert_eq!(
            agent.run_turn("hello", |_| {}).await.unwrap(),
            "backup answer"
        );
        down.assert_async().await;
        fallback.assert_async().await;
        let usage = store.model_usage_breakdown().unwrap();
        assert_eq!(usage[0].model, "backup-model", "the fallback ran untiered");

        // A healthy session model answers on the tier, and its spend is
        // recorded under `model@tier` so it prices at the tier's rate.
        server.reset();
        let fast = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex(
                r#""service_tier":"ultrafast""#.into(),
            ))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("fast answer"))
            .expect(1)
            .create_async()
            .await;
        assert_eq!(
            agent.run_turn("again", |_| {}).await.unwrap(),
            "fast answer"
        );
        fast.assert_async().await;
        let usage = store.model_usage_breakdown().unwrap();
        assert!(
            usage.iter().any(|u| u.model == "gpt-6-1-sol@ultrafast"),
            "{usage:?}"
        );

        // Back on the default tier the field is simply absent.
        server.reset();
        let default_tier = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("service_tier".into()))
            .expect(0)
            .create_async()
            .await;
        let plain = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("plain answer"))
            .create_async()
            .await;
        agent.set_service_tier(None);
        assert_eq!(
            agent.run_turn("once more", |_| {}).await.unwrap(),
            "plain answer"
        );
        default_tier.assert_async().await;
        plain.assert_async().await;
    }

    #[tokio::test]
    async fn the_fallback_chain_is_exhausted_before_the_turn_fails() {
        let mut server = mockito::Server::new_async().await;
        let all_down = server
            .mock("POST", "/chat/completions")
            .with_status(503)
            .with_body(r#"{"error":{"title":"The model provider returned an error."}}"#)
            .expect(4) // 2 attempts on the session model, then 2 on the backup
            .create_async()
            .await;

        let retry = RetryPolicy {
            fallback_models: vec!["backup-model".to_string()],
            ..fast_retry(2)
        };
        let mut agent = retry_test_agent(server.url(), retry);
        agent
            .run_turn("hello", |_| {})
            .await
            .expect_err("every model is down, so the turn must still fail");
        all_down.assert_async().await;
    }

    #[tokio::test]
    async fn failures_are_appended_to_the_error_log() {
        let mut server = mockito::Server::new_async().await;
        let provider_body = r#"{"error":{"title":"The model provider returned an error.","detail":"upstream closed the stream"}}"#;
        server
            .mock("POST", "/chat/completions")
            .with_status(502)
            .with_body(provider_body)
            .create_async()
            .await;

        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("errors.jsonl");
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let config = AgentConfig {
            system_prompt: None,
            retry: fast_retry(2),
            error_log: Some(log.clone()),
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(client, ToolRegistry::new(), store, session, config).unwrap();

        agent.run_turn("hello", |_| {}).await.unwrap_err();

        let body = std::fs::read_to_string(&log).unwrap();
        let entries: Vec<serde_json::Value> = body
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        // One "retrying" entry for the backoff attempt, then the terminal
        // failure — each stamped and self-describing for later digging.
        assert_eq!(entries.len(), 2, "log should hold retry + failure: {body}");
        assert_eq!(entries[0]["event"], "retrying");
        assert_eq!(entries[0]["attempt"], 1);
        assert!(entries[0]["error"].as_str().unwrap().contains("502"));
        assert_eq!(entries[1]["event"], "turn_failed");
        assert_eq!(entries[1]["kind"], "retries_exhausted");
        assert_eq!(entries[1]["model"], "claude-opus-4-8");
        assert_eq!(entries[1]["endpoint"], server.url());
        assert!(entries[1]["ts"].as_str().unwrap().ends_with('Z'));
        // The terminal entry keeps what the provider actually said, not just
        // the one-line summary, so a failure is diagnosable from the log alone.
        assert_eq!(entries[1]["status"], 502);
        assert_eq!(entries[1]["detail"], provider_body);
        assert!(entries[1]["error"]
            .as_str()
            .unwrap()
            .contains("upstream closed the stream"));
    }

    #[tokio::test]
    async fn unattended_turn_survives_six_consecutive_capacity_errors() {
        for status in [429, 529] {
            recover_after_overload(status).await;
        }
    }

    async fn recover_after_overload(status: usize) {
        let mut server = mockito::Server::new_async().await;
        let limited = server
            .mock("POST", "/chat/completions")
            .with_status(status)
            .expect(6)
            .create_async()
            .await;
        let resumed = server
            .mock("POST", "/chat/completions")
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("recovered"))
            .expect(1)
            .create_async()
            .await;
        let retry = RetryPolicy {
            rate_limit_base_delay: std::time::Duration::ZERO,
            base_delay: std::time::Duration::ZERO,
            ..RetryPolicy::unattended()
        };
        let mut agent = retry_test_agent(server.url(), retry);
        assert_eq!(
            agent.run_turn("continue", |_| {}).await.unwrap(),
            "recovered"
        );
        limited.assert_async().await;
        resumed.assert_async().await;
    }

    #[tokio::test]
    async fn a_rate_limit_gets_the_longer_budget_and_obeys_retry_after() {
        let mut server = mockito::Server::new_async().await;
        let limited = server
            .mock("POST", "/chat/completions")
            .with_status(429)
            .with_header("retry-after-ms", "600")
            .with_body(r#"{"error":{"title":"The model provider returned an error."}}"#)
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

        // Blips get 2 tries; a 429 gets 3 and its own (still tiny) floor.
        let retry = RetryPolicy {
            rate_limit_max_attempts: 3,
            ..fast_retry(2)
        };
        let mut agent = retry_test_agent(server.url(), retry);
        let mut retries = Vec::new();
        let out = agent
            .run_turn("hello", |e| {
                if let AgentEvent::Retrying {
                    attempt,
                    max_attempts,
                    delay_ms,
                    status,
                    ..
                } = e
                {
                    retries.push((*attempt, *max_attempts, *delay_ms, *status));
                }
            })
            .await
            .expect("the turn should survive a rate limit and finish");

        assert_eq!(out, "recovered");
        // The notice reports the rate-limit budget, not the blip one, and the
        // wait is the server's hint exactly: jittering it down would re-send
        // before the server said it may.
        assert_eq!(retries.len(), 1);
        let (attempt, max_attempts, delay_ms, status) = retries[0];
        assert_eq!((attempt, max_attempts, status), (1, 3, Some(429)));
        assert_eq!(delay_ms, 600, "wait must be the server's hint, unshortened");
        limited.assert_async().await;
        good.assert_async().await;
    }

    #[tokio::test]
    async fn a_retry_after_past_the_policy_ends_the_turn_with_the_rate_limit() {
        let mut server = mockito::Server::new_async().await;
        let limited = server
            .mock("POST", "/chat/completions")
            .with_status(429)
            .with_header("retry-after", "3600")
            .with_body(r#"{"error":{"title":"Rate limit reached."}}"#)
            .expect(1) // never re-sent: an hour's nap is not a retry
            .create_async()
            .await;

        let mut agent = retry_test_agent(server.url(), fast_retry(4));
        let started = std::time::Instant::now();
        let err = agent
            .run_turn("hello", |_| {})
            .await
            .expect_err("a rate limit the policy won't wait out must surface");
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        assert!(err.to_string().contains("429"), "{err}");
        limited.assert_async().await;
    }

    #[tokio::test]
    async fn the_attempt_budget_is_fixed_by_the_first_failure() {
        let mut server = mockito::Server::new_async().await;
        // Two blips, then a rate limit: the notices keep the blip budget they
        // announced instead of flipping to the rate-limit one mid-sequence.
        let blips = server
            .mock("POST", "/chat/completions")
            .with_status(502)
            .with_body(r#"{"error":{"title":"The model provider returned an error."}}"#)
            .expect(2)
            .create_async()
            .await;
        let limited = server
            .mock("POST", "/chat/completions")
            .with_status(429)
            .with_header("retry-after-ms", "1")
            .with_body(r#"{"error":{"title":"Rate limit reached."}}"#)
            .expect(1)
            .create_async()
            .await;

        let retry = RetryPolicy {
            rate_limit_max_attempts: 6,
            ..fast_retry(3)
        };
        let mut agent = retry_test_agent(server.url(), retry);
        let mut notices = Vec::new();
        let err = agent
            .run_turn("hello", |e| {
                if let AgentEvent::Retrying {
                    attempt,
                    max_attempts,
                    ..
                } = e
                {
                    notices.push((*attempt, *max_attempts));
                }
            })
            .await
            .expect_err("three attempts is the blip budget, so the third failure ends it");
        assert_eq!(notices, vec![(1, 3), (2, 3)]);
        assert!(
            matches!(err, AgentError::RetriesExhausted { attempts: 3, .. }),
            "{err}"
        );
        blips.assert_async().await;
        limited.assert_async().await;
    }

    #[tokio::test]
    async fn a_stream_cut_off_mid_reply_is_retried() {
        let mut server = mockito::Server::new_async().await;
        // First call: a 200 whose SSE body stops mid-reply — tokens flowed but
        // no finish reason / [DONE] ever arrived (an upstream timeout dropping
        // the connection). The turn must retry, not end on the truncated text.
        let cut = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"I'll rewrite \"}}]}\n\n",
            )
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

        let mut agent = retry_test_agent(server.url(), fast_retry(4));
        let mut retries = Vec::new();
        let out = agent
            .run_turn("hello", |e| {
                if let AgentEvent::Retrying { error, .. } = e {
                    retries.push(error.clone());
                }
            })
            .await
            .expect("the turn should survive a cut-off stream and finish");

        assert_eq!(out, "recovered");
        assert_eq!(retries.len(), 1);
        assert!(
            retries[0].contains("connection closed"),
            "event should say the stream was cut off: {}",
            retries[0]
        );
        cut.assert_async().await;
        good.assert_async().await;
    }

    /// A proxy that hits its upstream timeout mid tool call can end the
    /// stream *cleanly* — finish reason, `[DONE]`, no usage — with the call's
    /// arguments stopped mid-value (`{"agents": ` was the field case). That
    /// is a cut-off reply, not a malformed call: retry the request instead
    /// of handing the model a fragment it then apologises for.
    #[tokio::test]
    async fn a_tool_call_cut_off_mid_arguments_is_retried_even_when_the_stream_ends_cleanly() {
        let mut server = mockito::Server::new_async().await;
        let cut = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,",
                "\"id\":\"call_1\",\"function\":{\"name\":\"spawn_agents\",",
                "\"arguments\":\"{\\\"agents\\\": \"}}]}}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n",
            ))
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

        let mut agent = retry_test_agent(server.url(), fast_retry(4));
        let mut retries = Vec::new();
        let out = agent
            .run_turn("hello", |e| {
                if let AgentEvent::Retrying { error, .. } = e {
                    retries.push(error.clone());
                }
            })
            .await
            .expect("the turn should retry the cut-off call and finish");

        assert_eq!(out, "recovered");
        assert_eq!(retries.len(), 1, "{retries:?}");
        assert!(
            retries[0].contains("spawn_agents") && retries[0].contains("before"),
            "event should name the cut-off call: {}",
            retries[0]
        );
        cut.assert_async().await;
        good.assert_async().await;
        // Nothing of the fragment reached the transcript: the model never
        // sees a half call it has to explain away.
        assert!(
            agent
                .messages()
                .iter()
                .all(|m| !serde_json::to_string(m).unwrap().contains("spawn_agents")),
            "the cut-off call must not reach the transcript"
        );
    }

    #[test]
    fn cut_off_call_spares_the_model_s_own_limits_and_healable_calls() {
        use super::cut_off_call;
        use harness_llm::stream::AssembledMessage;
        use harness_llm::types::{FunctionCall, ToolCall};
        let call = |args: &str| ToolCall {
            id: "c".into(),
            kind: "function".into(),
            function: FunctionCall {
                name: "spawn_agents".into(),
                arguments: args.into(),
            },
        };
        let reply = |args: &str, finish: &str| AssembledMessage {
            tool_calls: vec![call(args)],
            finish_reason: Some(finish.into()),
            ..AssembledMessage::default()
        };
        assert!(cut_off_call(&reply("{\"agents\": ", "stop")).is_some());
        assert!(cut_off_call(&reply("{\"agents\": ", "tool_calls")).is_some());
        // The reply's own token limit: the turn tells the model to emit less.
        assert!(cut_off_call(&reply("{\"agents\": ", "length")).is_none());
        // One bracket short heals in place — no round trip either way.
        assert!(cut_off_call(&reply("{\"agents\": []", "stop")).is_none());
        // Malformed but finished is the model's mistake, bounced as usual.
        assert!(cut_off_call(&reply("{\"agents\": [],}", "stop")).is_none());
        assert!(cut_off_call(&reply("{\"agents\": []}", "stop")).is_none());
    }

    #[tokio::test]
    async fn retries_exhausted_reports_attempts_model_and_endpoint() {
        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/chat/completions")
            .with_status(502)
            .with_body(r#"{"error":{"title":"The model provider returned an error."}}"#)
            .create_async()
            .await;

        let mut agent = retry_test_agent(server.url(), fast_retry(2));
        let err = agent.run_turn("hello", |_| {}).await.unwrap_err();

        match &err {
            AgentError::RetriesExhausted {
                attempts,
                model,
                endpoint,
                source,
            } => {
                assert_eq!(*attempts, 2);
                assert_eq!(model, "claude-opus-4-8");
                assert_eq!(endpoint, &server.url());
                assert!(matches!(source.as_ref(), LlmError::Api { status: 502, .. }));
            }
            other => panic!("expected RetriesExhausted, got {other:?}"),
        }
        // The display alone should carry everything needed to debug it.
        let msg = err.to_string();
        assert!(msg.contains("2 times"), "attempts missing from: {msg}");
        assert!(msg.contains("claude-opus-4-8"), "model missing from: {msg}");
        assert!(msg.contains("502"), "status missing from: {msg}");
    }

    #[tokio::test]
    async fn non_transient_errors_fail_fast_without_retry() {
        let mut server = mockito::Server::new_async().await;
        // expect(1): a retried 401 would trip this mock's assertion below.
        let mock = server
            .mock("POST", "/chat/completions")
            .with_status(401)
            .with_body(r#"{"error":{"message":"Invalid API key"}}"#)
            .expect(1)
            .create_async()
            .await;

        let mut agent = retry_test_agent(server.url(), fast_retry(4));
        let mut retried = false;
        let err = agent
            .run_turn("hello", |e| {
                if matches!(e, AgentEvent::Retrying { .. }) {
                    retried = true;
                }
            })
            .await
            .unwrap_err();

        assert!(!retried, "a 401 must not be retried");
        // Still the plain Llm error, so hosts' auth handling (the inline
        // key-entry card, the /auth hint) keeps matching on it.
        assert!(matches!(
            err,
            AgentError::Llm(LlmError::Api { status: 401, .. })
        ));
        mock.assert_async().await;
    }

    /// SSE for a prose reply whose final chunk reports usage with cached and
    /// cache-write prompt tokens (the OpenAI + Anthropic shapes combined).
    fn sse_prose_with_cached_usage(text: &str) -> String {
        let content = serde_json::json!({
            "choices": [{
                "index": 0,
                "delta": { "content": text },
                "finish_reason": "stop"
            }]
        });
        let usage = serde_json::json!({
            "choices": [],
            "usage": {
                "prompt_tokens": 1000,
                "completion_tokens": 20,
                "total_tokens": 1020,
                "prompt_tokens_details": { "cached_tokens": 900 },
                "cache_creation_input_tokens": 80
            }
        });
        format!("data: {content}\n\ndata: {usage}\n\ndata: [DONE]\n\n")
    }

    #[tokio::test]
    async fn separately_reported_cache_tokens_count_once_in_the_ledger_and_log() {
        let mut server = mockito::Server::new_async().await;
        let usage = serde_json::json!({"choices": [], "usage": {
            "prompt_tokens": 3, "completion_tokens": 20,
            "cache_read_input_tokens": 900, "cache_creation_input_tokens": 80
        }});
        let body =
            sse_prose("done").replace("data: [DONE]", &format!("data: {usage}\n\ndata: [DONE]"));
        let mock = server
            .mock("POST", "/chat/completions")
            .with_header("content-type", "text/event-stream")
            .with_body(body)
            .expect(2)
            .create_async()
            .await;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("requests.jsonl");
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "m");
        let client = OxenClient::new(server.url(), "key", "m");
        let mut agent = Agent::new(
            client,
            ToolRegistry::new(),
            store.clone(),
            session,
            AgentConfig {
                request_log: Some(log.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        agent.run_turn("go", |_| {}).await.unwrap();
        let (_, tokens) = agent
            .complete_as("side", "summarize", "oneshot")
            .await
            .unwrap();
        mock.assert_async().await;
        let row: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(log).unwrap()).unwrap();
        assert_eq!(row["usage"]["prompt_tokens"], 3);
        assert_eq!(row["usage"]["full_prompt_tokens"], 983);
        assert_eq!(row["cache_hit_ratio"], 0.916);
        assert_eq!(agent.prompt_tokens_used(), 983);
        assert_eq!(agent.tokens_used(), 1003);
        assert_eq!(tokens, 1003);
        let totals = store.cache_usage_totals().unwrap();
        assert_eq!(totals.prompt_tokens, 1966);
        assert_eq!(totals.cached_prompt_tokens, 1800);
        assert_eq!(totals.cache_write_tokens, 160);
    }

    #[tokio::test]
    async fn claude_requests_carry_cache_anchors_and_cached_usage_is_tallied() {
        let mut server = mockito::Server::new_async().await;
        // The mock only matches a request whose body carries a cache_control
        // marker — a request without anchors gets no response and errors.
        server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("cache_control".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose_with_cached_usage("done"))
            .create_async()
            .await;

        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let mut agent = Agent::new(
            client,
            ToolRegistry::new(),
            store.clone(),
            session,
            AgentConfig::default(),
        )
        .unwrap();

        let out = agent.run_turn("hello", |_| {}).await.unwrap();
        assert_eq!(out, "done");
        // The provider's cache split is tallied on the agent…
        assert_eq!(agent.prompt_tokens_used(), 1000);
        assert_eq!(agent.cached_prompt_tokens_used(), 900);
        assert_eq!(agent.cache_write_tokens_used(), 80);
        // …and persisted on the usage ledger.
        let totals = store.cache_usage_totals().unwrap();
        assert_eq!(totals.cached_prompt_tokens, 900);
        assert_eq!(totals.cache_write_tokens, 80);
    }

    #[tokio::test]
    async fn a_call_ends_with_an_exact_speed_reading_for_the_answering_model() {
        let mut server = mockito::Server::new_async().await;
        let reasoning = serde_json::json!({
            "choices": [{ "index": 0, "delta": { "reasoning_content": "thinking it over" } }]
        });
        let body = format!(
            "data: {reasoning}\n\n{}",
            sse_prose_with_cached_usage("done")
        );
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(body)
            .create_async()
            .await;
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "local-model");
        let client = OxenClient::new(server.url(), "key", "local-model");
        let mut agent = Agent::new(
            client,
            ToolRegistry::new(),
            store,
            session,
            AgentConfig {
                model: "local-model".into(),
                ..AgentConfig::default()
            },
        )
        .unwrap();

        let mut readings = Vec::new();
        agent
            .run_turn("hello", |e| {
                if let AgentEvent::Throughput(r) = e {
                    readings.push(r.clone());
                }
            })
            .await
            .unwrap();
        // Reasoning starts the clock (a thinking model is generating before
        // any visible text), and the call closes on the endpoint's count.
        let first = readings.first().expect("a live reading");
        assert!(!first.done);
        let last = readings.last().expect("a final reading");
        assert!(last.done && last.exact);
        assert_eq!(last.output_tokens, 20);
        assert_eq!(last.model, "local-model");
        assert_eq!(readings.iter().filter(|r| r.done).count(), 1);
        // A mock reply lands in one burst, too short to time, so the agent
        // keeps no reading for the idle prompt rather than a rateless one.
        assert!(last.tokens_per_sec().is_none());
        assert_eq!(agent.last_throughput(), None);
    }

    #[tokio::test]
    async fn non_anthropic_models_send_plain_requests_in_auto_mode() {
        let mut server = mockito::Server::new_async().await;
        // Match only a request with no cache_control anywhere in the body.
        server
            .mock("POST", "/chat/completions")
            .match_request(|req| {
                !String::from_utf8_lossy(req.body().unwrap()).contains("cache_control")
            })
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("plain"))
            .create_async()
            .await;

        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "qwen3-8b");
        let client = OxenClient::new(server.url(), "key", "qwen3-8b");
        let config = AgentConfig {
            model: "qwen3-8b".into(),
            system_prompt: None,
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(client, ToolRegistry::new(), store, session, config).unwrap();

        let out = agent.run_turn("hello", |_| {}).await.unwrap();
        assert_eq!(out, "plain");
    }

    #[tokio::test]
    async fn requested_max_tokens_is_clamped_to_the_model_output_ceiling() {
        let mut server = mockito::Server::new_async().await;
        // Only a request asking for the *clamped* reply size matches — the
        // model's reported 2000-token ceiling, not the 4096 default reserve.
        server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::PartialJson(serde_json::json!({
                "max_tokens": 2000
            })))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("capped"))
            .create_async()
            .await;

        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let config = AgentConfig {
            system_prompt: None,
            max_output_tokens: Some(2000),
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(client, ToolRegistry::new(), store, session, config).unwrap();

        let out = agent.run_turn("hello", |_| {}).await.unwrap();
        assert_eq!(out, "capped");
    }

    #[test]
    fn the_reply_cap_follows_what_is_known_about_the_model() {
        use crate::config::{KNOWN_MODEL_RESPONSE_RESERVE, UNKNOWN_MODEL_RESPONSE_RESERVE};
        let config = |response_reserve, max_output_tokens| AgentConfig {
            response_reserve,
            max_output_tokens,
            ..AgentConfig::default()
        };
        // Unknown model: the small reserve any endpoint accepts.
        assert_eq!(
            config(None, None).effective_response_reserve(),
            UNKNOWN_MODEL_RESPONSE_RESERVE
        );
        // A known large ceiling: room for a whole file in one tool call.
        assert_eq!(
            config(None, Some(128_000)).effective_response_reserve(),
            KNOWN_MODEL_RESPONSE_RESERVE
        );
        // A known small ceiling is never exceeded.
        assert_eq!(
            config(None, Some(2_000)).effective_response_reserve(),
            2_000
        );
        // A caller's own ceiling wins, still under the model's.
        assert_eq!(
            config(Some(8_192), Some(128_000)).effective_response_reserve(),
            8_192
        );
        assert_eq!(
            config(Some(8_192), Some(2_000)).effective_response_reserve(),
            2_000
        );
        // A catalog that reports 0 knows nothing.
        assert_eq!(
            config(None, Some(0)).effective_response_reserve(),
            UNKNOWN_MODEL_RESPONSE_RESERVE
        );
    }

    #[tokio::test]
    async fn the_request_log_classifies_prefixes_across_rounds() {
        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_snap_call())
            .expect(1)
            .create_async()
            .await;
        server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex("image attached below|snap".into()))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose("finished"))
            .create_async()
            .await;

        struct NoopSnap;
        #[derive(serde::Deserialize, schemars::JsonSchema)]
        struct NoopArgs {}
        #[async_trait::async_trait]
        impl harness_tools::TypedTool for NoopSnap {
            const NAME: &'static str = "snap";
            type Args = NoopArgs;
            fn description(&self) -> &str {
                "noop"
            }
            async fn run(
                &self,
                _: NoopArgs,
                _call: &harness_tools::CallContext,
            ) -> Result<String, harness_tools::ToolError> {
                Ok("ok".into())
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("requests.jsonl");
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let mut tools = ToolRegistry::new();
        tools.register_typed(NoopSnap);
        let config = AgentConfig {
            system_prompt: None,
            request_log: Some(log.clone()),
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(client, tools, store, session, config).unwrap();

        let out = agent.run_turn("snap it", |_| {}).await.unwrap();
        assert_eq!(out, "finished");

        let body = std::fs::read_to_string(&log).unwrap();
        let entries: Vec<serde_json::Value> = body
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(entries.len(), 2, "one entry per model call: {body}");
        // First call has no predecessor; the tool round only appends to it —
        // the cache-friendly shape the diagnostics are there to confirm.
        assert_eq!(entries[0]["event"], "model_request");
        assert_eq!(entries[0]["prefix"], "first");
        assert_eq!(entries[1]["prefix"], "append_only");
        assert_eq!(entries[1]["tools_changed"], false);
        assert!(entries[1]["latency_ms"].as_u64().is_some());
    }
}
