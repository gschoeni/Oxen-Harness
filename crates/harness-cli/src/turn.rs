//! Driving one turn (or a queue of them) through the agent, plus the shared
//! turn-status reporting both terminals use.
//!
//! [`run_turn_and_drain`] is the single entry point the REPL and `/queue run`
//! go through: on a live TTY it hands off to the sticky composer
//! ([`crate::live`]), otherwise it drives the classic [`TurnRenderer`] path
//! and drains stacked messages after. The report helpers ([`retry_notice`],
//! [`turn_failure_lines`], [`MeterFacts`]) live here so the classic
//! prompt and the live composer explain a turn the same way.

use std::cell::RefCell;
use std::rc::Rc;

use anyhow::Result;
use harness_agent::Agent;

use crate::queue::MessageQueue;
use crate::render::{truncate, TurnRenderer};
use crate::spend::{live_spend, Ledger, PriceLabel, Spend, Tokens};
use crate::theme::Ui;
use crate::{attach, brave, commands, live, pricing};

/// What to drive through the agent for one turn: a fresh prompt (the normal
/// case), or a continuation of the transcript's dangling last turn — `/retry`
/// after a failure, with no user message re-appended.
#[derive(Debug, Clone)]
pub(crate) enum TurnRequest {
    Prompt(String),
    Continue,
    /// Hand the agent what finished in the background while it was idle (a
    /// check-in, a build), with no new message from the user.
    Deliver,
}

/// Whether the transcript stops mid-turn — it ends on a user message (the
/// reply never arrived: a provider error, no internet, a crash) or on a tool
/// result the model never got to react to. Such a session can be continued in
/// place with `/retry` (`Agent::continue_turn`).
pub(crate) fn ends_mid_turn(messages: &[harness_llm::ChatMessage]) -> bool {
    messages
        .last()
        .is_some_and(|m| m.role == "user" || m.role == "tool")
}

/// The one-line notice for a transient model-call failure being retried with
/// backoff — shared by the classic renderer and the live composer.
pub(crate) fn retry_notice(
    attempt: u32,
    max_attempts: u32,
    delay_ms: u64,
    error: &str,
    switching_to: Option<&str>,
) -> String {
    // A model switch is the more useful headline: the attempt counter is
    // starting over on a different endpoint, so reporting it as "attempt 5 of
    // 4" would read as a bug.
    if let Some(model) = switching_to {
        return format!("{error} — {max_attempts} attempts spent, continuing on {model}");
    }
    let secs = (delay_ms as f64 / 1000.0).ceil() as u64;
    format!(
        "{error} — retrying in {secs}s (attempt {} of {max_attempts})",
        attempt + 1
    )
}

/// Whether a failed turn is worth pre-filling `/retry` for: the transcript
/// stops mid-turn (so there's a dangling turn to re-drive) and the failure
/// isn't an auth one (where `/auth` is the fix, not a retry). Both terminals
/// use this to seed the next prompt with `/retry` so a bare ⏎ tries again.
pub(crate) fn seed_retry(
    messages: &[harness_llm::ChatMessage],
    err: &harness_agent::AgentError,
) -> bool {
    ends_mid_turn(messages) && !commands::auth::is_auth_error(&err.to_string())
}

/// Where to add credits, when that is what `err` calls for. Looks the account
/// up on the hub, so await it before borrowing any terminal state.
pub(crate) async fn top_up_url(agent: &Agent, err: &harness_agent::AgentError) -> Option<String> {
    if !err.llm().is_some_and(|e| e.is_out_of_credits()) {
        return None;
    }
    harness_runtime::credits::top_up_url(agent.base_url()).await
}

/// The way out of an empty balance. The address is spelled out, so it can be
/// opened or copied in a terminal without clickable labels too.
fn top_up_line(ui: &Ui, url: &str) -> String {
    format!("  {} {}", ui.cream("Add credits:"), ui.link(url))
}

/// The failure report for a turn that died even after retries: what happened,
/// then how to pick the conversation back up — now (`/retry`, `/model`) or
/// later (`--continue` / `--resume`). Auth failures get the `/auth` hint
/// instead of the generic recovery lines; `retry_seeded` says the prompt was
/// pre-filled with `/retry`, so the hint points at ⏎ instead. `top_up` is
/// [`top_up_url`]'s answer for this error. Shared by the
/// classic prompt and the live composer so both terminals explain the same
/// way out.
pub(crate) fn turn_failure_lines(
    agent: &Agent,
    ui: &Ui,
    err: &harness_agent::AgentError,
    retry_seeded: bool,
    top_up: Option<&str>,
) -> Vec<String> {
    let mut lines = vec![format!("  {}", ui.red(&ui.death()))];
    // A local model the memory guard just stopped is why its endpoint
    // stopped answering: say that first, and how to get it back.
    if let Some(stop) = crate::memory_gauge::recent_stop(agent.model()) {
        lines.push(format!("  {}", ui.brown(&format!("⚠ {}", stop.message))));
        lines.push(format!(
            "  {}",
            ui.dim("Free some memory and start the model again, or switch to a smaller or cloud model with /model.")
        ));
    }
    // The local server exited under the request: the reason (when the guard
    // stopped it) is the headline, not a connection error the user can't act on.
    if let harness_agent::AgentError::LocalServerGone { reason, .. } = err {
        if let Some(why) = reason {
            lines.push(format!("  {}", ui.brown(&format!("⚠ {why}"))));
        }
        lines.push(format!(
            "  {}",
            ui.dim("Start the model again to continue, or switch to a smaller or cloud model with /model.")
        ));
        return lines;
    }
    // Retries exhausted is the "endpoint is down" case: break the report into
    // what failed, the last error, and where — a headline the eye can't skip,
    // instead of one long dim line.
    if let harness_agent::AgentError::RetriesExhausted {
        attempts,
        model,
        endpoint,
        source,
    } = err
    {
        lines.push(format!(
            "  {}",
            ui.red(&format!(
                "The model endpoint failed {attempts} times in a row — the turn did not finish."
            )),
        ));
        lines.push(format!("  {}", ui.cream(&format!("Last error: {source}"))));
        lines.push(format!("  {}", ui.dim(&format!("({model} at {endpoint})"))));
    } else {
        lines.push(format!(
            "  {}",
            ui.dim(&format!("The trail guide says: {err}"))
        ));
    }
    if let Some(url) = top_up {
        lines.push(top_up_line(ui, url));
    }
    if let Some(hint) = commands::auth::auth_hint(ui, &err.to_string()) {
        lines.push(hint);
        return lines;
    }
    lines.push(format!(
        "  {}",
        ui.dim("Nothing is lost — every step is saved in the trail journal.")
    ));
    lines.push(format!(
        "  {} {}",
        ui.dim("·"),
        ui.dim(if retry_seeded {
            "/retry is ready below — press ⏎ to try again · /model <name> to switch oxen first"
        } else {
            "/retry to try the turn again · /model <name> to switch oxen first"
        }),
    ));
    lines.push(format!(
        "  {} {}",
        ui.dim("·"),
        ui.dim(&format!(
            "later: oxen-harness --continue (or --resume {}), then /retry",
            agent.session_id()
        )),
    ));
    lines.push(format!(
        "  {} {}",
        ui.dim("·"),
        ui.dim("full error details: ~/.oxen-harness/errors.jsonl"),
    ));
    lines
}

/// Whether the sticky-bottom live composer should drive this turn: only for an
/// interactive, animating TTY. Pipes, tests, `NO_COLOR`, and `TERM=dumb` fall
/// back to the classic blocking prompt with unchanged behavior.
pub(crate) fn live_enabled(ui: &Ui) -> bool {
    use std::io::IsTerminal;
    std::io::stdout().is_terminal() && ui.animates()
}

/// Run one turn (a prompt or a `/retry` continuation), then auto-drain any
/// stacked messages in order. On a live TTY this hands off to the sticky
/// composer (which lets the user keep stacking while turns run); otherwise it
/// runs the classic prompt and drains after.
/// Returns `Ok(true)` when the session should end (Ctrl-D). A Ctrl-C only
/// cancels the running turn and its drain — the caller returns to the prompt.
///
/// Every message takes the same path, typed or stacked: see [`run_message`].
pub(crate) async fn run_turn_and_drain(
    agent: &mut Agent,
    request: TurnRequest,
    ui: &Ui,
    queue: &mut MessageQueue,
    carryover: &mut String,
) -> Result<bool> {
    // The status file follows the turn: busy from here, idle once the turn and
    // anything queued behind it are done, however they ended.
    let prompt = match &request {
        TurnRequest::Prompt(prompt) => Some(prompt.as_str()),
        TurnRequest::Continue | TurnRequest::Deliver => None,
    };
    crate::presence::busy(agent.session_id(), prompt);
    let outcome = drain(agent, request, ui, queue, carryover).await;
    crate::presence::idle(agent.session_id(), last_reply(agent.messages()).as_deref());
    outcome
}

/// The text of the newest assistant message that said anything.
pub(crate) fn last_reply(messages: &[harness_llm::ChatMessage]) -> Option<String> {
    messages
        .iter()
        .rev()
        .filter(|message| message.role == "assistant")
        .find_map(|message| {
            message
                .content_text()
                .filter(|text| !text.trim().is_empty())
        })
}

async fn drain(
    agent: &mut Agent,
    request: TurnRequest,
    ui: &Ui,
    queue: &mut MessageQueue,
    carryover: &mut String,
) -> Result<bool> {
    let mut request = request;
    loop {
        request = match run_message(agent, request, ui, queue, carryover).await? {
            TurnEnded::Exit => return Ok(true),
            TurnEnded::Stopped => return Ok(false),
            TurnEnded::SendNow(prompt) => {
                crate::presence::busy(agent.session_id(), Some(&prompt));
                TurnRequest::Prompt(prompt)
            }
            TurnEnded::Ran => {
                let Some(next) = queue.pop_front() else {
                    return Ok(false);
                };
                println!(
                    "  {} {}",
                    ui.brown("▶ rolling the wagon:"),
                    ui.cream(&truncate(&next, 80)),
                );
                crate::presence::busy(agent.session_id(), Some(&next));
                TurnRequest::Prompt(next)
            }
        };
    }
}

/// One message and everything a combo does with it. A chat on a combo has
/// its stage settled before the turn (the plan check may send the prompt to
/// the plan stage first). An auto combo then keeps going by itself: an
/// approved plan runs, the changes are reviewed, and the findings fixed, each
/// as a turn of its own.
async fn run_message(
    agent: &mut Agent,
    request: TurnRequest,
    ui: &Ui,
    queue: &mut MessageQueue,
    carryover: &mut String,
) -> Result<TurnEnded> {
    let mut request = request;
    let mut reviewed = false;
    let mut from_user = true;
    loop {
        let watch = crate::combo::watch_tree(agent, false);
        if let TurnRequest::Prompt(prompt) = &request {
            if let Err(e) = crate::combo::before_turn(agent, Some(prompt), ui).await {
                println!("  {} {}", ui.red("✗"), ui.dim(&format!("{e:#}")));
                // The turn never started, so the message is nowhere but here:
                // hand it back rather than make the user type it again.
                if from_user {
                    if carryover.trim().is_empty() {
                        carryover.clone_from(prompt);
                    } else {
                        queue.push_front(prompt.clone());
                    }
                }
                return Ok(TurnEnded::Stopped);
            }
        }
        let ended = run_one(agent, request, ui, queue, carryover).await?;
        if !matches!(ended, TurnEnded::Ran) {
            return Ok(ended);
        }
        // A stopped or failed turn is followed by nothing of the combo's own.
        // (A stop that lands while prose streams leaves a complete-looking
        // transcript, so the transcript's shape alone can't tell.)
        if ends_mid_turn(agent.messages()) || agent.last_turn_cut_short() {
            return Ok(TurnEnded::Ran);
        }
        let attended = crate::combo::Run::Attended;
        let changed = watch.is_some() && crate::combo::watch_tree(agent, false) != watch;
        let next = crate::combo::after_turn(agent, changed, &mut reviewed, attended, ui).await;
        let prompt = match next {
            Ok(crate::combo::Next::Wait) => return Ok(TurnEnded::Ran),
            Ok(crate::combo::Next::Turn(prompt)) => prompt,
            Ok(crate::combo::Next::Review) => {
                let root = crate::combo::workspace_of(agent);
                // However the review went, it has said so on screen.
                crate::commands::review::run_uncommitted(agent, ui, &root).await?;
                match crate::combo::fix_prompt(agent, attended, ui)? {
                    Some(prompt) => prompt,
                    None => return Ok(TurnEnded::Ran),
                }
            }
            Err(e) => {
                println!("  {} {}", ui.red("✗"), ui.dim(&format!("{e:#}")));
                return Ok(TurnEnded::Stopped);
            }
        };
        request = TurnRequest::Prompt(prompt);
        from_user = false;
    }
}

/// One turn, on whichever terminal is driving.
async fn run_one(
    agent: &mut Agent,
    request: TurnRequest,
    ui: &Ui,
    queue: &mut MessageQueue,
    carryover: &mut String,
) -> Result<TurnEnded> {
    if live_enabled(ui) {
        // Without a combo the composer drains the queue itself, so it stays
        // on screen from one stacked message to the next. On one, each message
        // needs its stage settled first, so it comes back here for that.
        let drain = crate::combo::chat(agent).is_none();
        // The live composer hands back any half-typed next message so the idle
        // prompt can keep it instead of wiping it when the turn ends.
        let (ended, draft) = live::run_prompt(agent, request, ui, queue, carryover, drain).await?;
        *carryover = draft;
        return Ok(ended);
    }
    run_prompt(agent, &request, ui, carryover).await
}

/// How a turn ended, as far as what runs next is concerned.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TurnEnded {
    /// The turn ran to completion (success or a reported failure).
    Ran,
    /// Ctrl-C cancelled it — stop draining, but keep the session.
    Stopped,
    /// The user cut it short so that this message runs now.
    SendNow(String),
    /// The user asked to end the session.
    Exit,
}

/// Run one turn, racing it against Ctrl-C. A Ctrl-C cancels the in-flight
/// turn and returns [`TurnEnded::Stopped`] so the caller stops
/// draining the queue — the session itself continues at the prompt.
///
/// `carryover` seeds the next idle prompt: a retryable failure fills it with
/// `/retry` so a bare ⏎ re-drives the dangling turn; a finished turn clears
/// any stale seed (in the classic prompt this string is ours alone — there is
/// no mid-turn composer that could hold the user's typing).
async fn run_prompt(
    agent: &mut Agent,
    request: &TurnRequest,
    ui: &Ui,
    carryover: &mut String,
) -> Result<TurnEnded> {
    let (text, attachments) = match request {
        TurnRequest::Prompt(prompt) => {
            let (text, attachments, warnings) = attach::extract_attachments(prompt);
            for w in &warnings {
                println!("  {} {}", ui.red("⚠"), ui.dim(w));
            }
            if !attachments.is_empty() {
                let names: Vec<&str> = attachments.iter().map(|a| a.filename.as_str()).collect();
                println!(
                    "  {} {}",
                    ui.green("📎 attached:"),
                    ui.cream(&names.join(", "))
                );
            }
            (text, attachments)
        }
        // A retry re-drives the transcript as-is; there is no new message.
        TurnRequest::Continue | TurnRequest::Deliver => (String::new(), Vec::new()),
    };

    let renderer = Rc::new(RefCell::new(TurnRenderer::new(ui.clone())));
    renderer.borrow_mut().begin_thinking();

    let cb = renderer.clone();
    let mut on_event = move |event: &harness_agent::AgentEvent| cb.borrow_mut().on_event(event);

    let result = tokio::select! {
        // Ctrl-C cancels the in-flight turn; the session continues.
        _ = tokio::signal::ctrl_c() => {
            renderer.borrow_mut().finish();
            println!();
            for line in crate::interrupt::interrupted_lines(ui, ends_mid_turn(agent.messages())) {
                println!("{line}");
            }
            return Ok(TurnEnded::Stopped);
        }
        result = async {
            match request {
                TurnRequest::Continue => agent.continue_turn(&mut on_event).await,
                TurnRequest::Deliver => agent
                    .deliver_pending(&mut on_event)
                    .await
                    .map(Option::unwrap_or_default),
                TurnRequest::Prompt(_) => {
                    agent.run_turn_with_attachments(text, attachments, &mut on_event).await
                }
            }
        } => result,
    };
    renderer.borrow_mut().finish();
    let needs_brave_key = renderer.borrow().needs_brave_key();

    match result {
        Ok(_) => {
            carryover.clear();
            // Learn this model's rate (once) so the trailer can show the
            // session's running cost. Cheap when already cached.
            pricing::warm_for(agent.base_url(), agent.model()).await;
            print_context_usage(agent, ui);
            // Offer to set up web search if the model tried it without a key.
            if needs_brave_key {
                brave::prompt_after_failed_search(ui);
            }
            Ok(TurnEnded::Ran)
        }
        Err(e) => {
            println!();
            let seeded = seed_retry(agent.messages(), &e);
            let top_up = top_up_url(agent, &e).await;
            for line in turn_failure_lines(agent, ui, &e, seeded, top_up.as_deref()) {
                println!("{line}");
            }
            if seeded {
                *carryover = "/retry".to_string();
            }
            Ok(TurnEnded::Ran)
        }
    }
}

/// A subtle trailer showing how full the model's context window is, set apart
/// from the turn's output by a blank line.
fn print_context_usage(agent: &Agent, ui: &Ui) {
    println!();
    for line in MeterFacts::of(agent).lines(ui) {
        println!("{line}");
    }
}

/// Everything the context-usage trailer is built from, snapshotted from the
/// agent so the live composer can rebuild the trailer while the agent is
/// busy: mid-turn `Usage` events update the fill and the root's own counters,
/// and lane spend landing in the ledger re-prices the total.
///
/// Two stacked lines come out of it, holding only what is worth a glance on
/// every turn; the breakdowns behind them live in `/usage` and `/model`:
///
/// 1. the live context-window fill (what's in the model's head *right now*,
///    which shrinks on compaction) and how often it was compacted, with the
///    model, branch and permission mode that frame it;
/// 2. the session's cumulative spend, tokens then price, and the generation
///    speed once a call has been timed.
///
/// A third appears only while a local model runs: the machine's memory.
///
/// Fill and spend are deliberately distinct: context fill ≠ total tokens used.
#[derive(Clone)]
pub(crate) struct MeterFacts {
    pub(crate) model: String,
    /// The combo stage that model is on, for a chat running a combo.
    pub(crate) stage: Option<harness_agent::UsageTags>,
    /// The model's context window, the denominator of the fill.
    pub(crate) window: usize,
    /// The current context fill.
    pub(crate) context_tokens: usize,
    /// The root agent's own cumulative input tokens this run — what a
    /// `Usage` event carries. They lead the ledger by the call in flight
    /// (the agent counts a request the moment it's sent; the ledger sees it
    /// when it settles), and that lead is what keeps the meter climbing.
    pub(crate) prompt_tokens: usize,
    /// The root agent's own cumulative output tokens this run.
    pub(crate) completion_tokens: usize,
    /// The session tree's usage ledger, subagents included. `None` prices
    /// the root's own counters alone.
    pub(crate) ledger: Option<Ledger>,
    /// The root's ledger spend from before this run (a resumed session):
    /// what its rows held beyond the live counters when the meters were
    /// armed, so the call in flight can be told apart from history.
    pub(crate) prior: Tokens,
    /// The agent's last call's final speed reading: the readout's figure at
    /// an idle prompt, where no live gauge has seen a call yet.
    pub(crate) last_speed: Option<harness_agent::Throughput>,
    /// Compression's running savings, while compression is on or auditing.
    pub(crate) savings: Option<Savings>,
    /// How many times the context has been compacted this run.
    pub(crate) compactions: usize,
}

/// What context compression has saved this session (`on`), or would have
/// saved (`audit`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Savings {
    pub(crate) audit: bool,
    pub(crate) tokens: usize,
}

impl Savings {
    /// The agent's savings so far, or `None` with compression off.
    pub(crate) fn of(agent: &Agent) -> Option<Self> {
        let mode = agent.compression_mode();
        (mode != harness_compress::CompressionMode::Off).then(|| Savings {
            audit: mode == harness_compress::CompressionMode::Audit,
            tokens: agent.tokens_saved(),
        })
    }

    /// The spend-line segment for compression actually in use (`on`), once
    /// there is something saved to report. Audit only estimates, so it stays
    /// out of the pinned meter; a `~0` reading is noise, and `/compression`
    /// already says the mode.
    ///
    /// `prompt_rate` is the session's average dollars per prompt token (see
    /// [`Spend::prompt_rate`]). The saved tokens are counted once per request
    /// they were trimmed from, and most of those re-sends would have been
    /// cache hits, so the list input rate would overstate the saving several
    /// times over. Without a rate (no catalog, an unpriced model) the segment
    /// reports tokens alone.
    fn segment(&self, prompt_rate: Option<f64>) -> Option<String> {
        if self.audit || self.tokens == 0 {
            return None;
        }
        let tokens = human_tokens(self.tokens);
        let usd = prompt_rate
            .map(|rate| crate::theme::format_usd(rate * self.tokens as f64))
            .filter(|usd| usd.chars().any(|c| ('1'..='9').contains(&c)));
        Some(match usd {
            Some(usd) => format!("⊙ saved ~{usd} ({tokens} tokens)"),
            None => format!("⊙ saved ~{tokens} tokens"),
        })
    }
}

impl MeterFacts {
    /// Snapshot the trailer's inputs from `agent`. Called between calls
    /// (turn boundaries, the idle prompt, a model switch), when the live
    /// counters and the ledger's root rows describe the same settled spend.
    pub(crate) fn of(agent: &Agent) -> Self {
        remember_permission_mode(agent);
        let live = Tokens::new(agent.prompt_tokens_used(), agent.completion_tokens_used());
        let ledger = Ledger::for_agent(agent);
        let prior = match ledger.as_ref().map(Ledger::root_usage) {
            Some(Ok(root)) => root.minus(live),
            Some(Err(e)) => {
                if let Some(ledger) = &ledger {
                    ledger.report_failure(&e);
                }
                Tokens::default()
            }
            None => Tokens::default(),
        };
        let tags = agent.usage_tags();
        Self {
            model: agent.model().to_string(),
            stage: (!tags.stage.is_empty()).then(|| tags.clone()),
            window: agent.context_window(),
            context_tokens: agent.context_tokens(),
            prompt_tokens: live.prompt,
            completion_tokens: live.completion,
            ledger,
            prior,
            last_speed: agent.last_throughput().cloned(),
            savings: Savings::of(agent),
            compactions: agent.compactions(),
        }
    }

    /// The trailer lines, themed and indented, fitted to the terminal.
    /// The workspace's git branch and the permission mode are read from the
    /// process (see [`git_branch`] and [`permission_mode`]).
    pub(crate) fn lines(&self, ui: &Ui) -> Vec<String> {
        self.lines_with(ui, &crate::speed::SpeedGauge::default())
    }

    /// [`Self::lines`] with the live `⚡ tok/s` readout at the end of the spend line.
    pub(crate) fn lines_with(&self, ui: &Ui, speed: &crate::speed::SpeedGauge) -> Vec<String> {
        meter_lines(
            ui,
            &Meters {
                model: &self.model,
                stage: self.stage.as_ref(),
                used: self.context_tokens,
                window: self.window,
                spend: self.spend(),
                branch: git_branch(),
                mode: permission_mode(),
                speed: speed.segment(ui).or_else(|| {
                    let last = self.last_speed.as_ref()?;
                    crate::speed::SpeedGauge::settled(last).segment(ui)
                }),
                memory: crate::memory_gauge::segment(ui),
                local: crate::local::is_local(&self.model),
                savings: self.savings,
                compactions: self.compactions,
            },
            meter_budget(),
        )
    }

    /// What the session has spent: the ledger's tree total, with the root's
    /// call in flight (the live counters' lead over the root's settled rows)
    /// in the token count, so it counts every lane and the tokens still move
    /// the moment a request is sent. Without a ledger, the root's own
    /// counters.
    fn spend(&self) -> Spend {
        let live = Tokens::new(self.prompt_tokens, self.completion_tokens);
        let Some(ledger) = &self.ledger else {
            return live_spend(&self.model, live);
        };
        let priced = ledger
            .root_usage()
            .and_then(|root| ledger.spend(live.plus(self.prior).minus(root)));
        match priced {
            Ok(spend) => spend,
            // The ledger is the meter's better source, not its only one: the
            // root's own figures stand in, and the cause is logged once.
            Err(e) => {
                ledger.report_failure(&e);
                live_spend(&self.model, live)
            }
        }
    }
}

/// Everything the meter lines report about the session right now.
struct Meters<'a> {
    model: &'a str,
    /// The combo stage the model is on.
    stage: Option<&'a harness_agent::UsageTags>,
    used: usize,
    window: usize,
    /// The session tree's token totals and price.
    spend: Spend,
    /// The workspace's git branch, when it is a git work tree.
    branch: Option<String>,
    /// The permission mode in force (`relaxed` / `cautious` / `yolo`).
    mode: Option<&'static str>,
    /// The generation-speed segment `(plain, styled)`, once a call was timed.
    speed: Option<(String, String)>,
    /// The `🧠` memory segment, while a local model runs.
    memory: Option<(String, String)>,
    /// The model runs on this machine (so it is free).
    local: bool,
    /// Compression's running savings, while compression is on or auditing.
    savings: Option<Savings>,
    /// How many times the context has been compacted this run.
    compactions: usize,
}

/// One `· `-joined piece of a meter line, with the width it costs and how
/// eagerly it gives way on a narrow terminal (higher `expendable` goes first).
struct Seg {
    plain: String,
    styled: String,
    expendable: u8,
}

impl Seg {
    fn new(plain: impl Into<String>, styled: impl Into<String>, expendable: u8) -> Self {
        Seg {
            plain: plain.into(),
            styled: styled.into(),
            expendable,
        }
    }
}

/// Render `segs` into one indented line, dropping the most expendable pieces
/// until the result fits `budget` columns. `budget` is `None` when the terminal
/// width is unknown (piped output, tests) — then nothing is dropped.
fn fit(mut segs: Vec<Seg>, budget: Option<usize>) -> String {
    if let Some(budget) = budget {
        // Two-space indent, plus a `· ` joiner ahead of every segment but the
        // first — the same arithmetic the render below uses.
        let width = |segs: &[Seg]| -> usize {
            2 + segs
                .iter()
                .map(|s| crate::width::str_width(&s.plain))
                .sum::<usize>()
                + 3 * segs.len().saturating_sub(1)
        };
        while width(&segs) > budget {
            // The most expendable segment goes first; a line's core figure
            // (expendable 0) is never dropped.
            let Some(worst) = segs
                .iter()
                .enumerate()
                .filter(|(_, s)| s.expendable > 0)
                .max_by_key(|(_, s)| s.expendable)
                .map(|(i, _)| i)
            else {
                break;
            };
            segs.remove(worst);
        }
    }
    let joined: Vec<&str> = segs.iter().map(|s| s.styled.as_str()).collect();
    format!("  {}", joined.join(" · "))
}

/// The meter lines for a set of figures, fitted to `budget` columns: context,
/// then spend and speed, then memory while a local model runs.
fn meter_lines(ui: &Ui, m: &Meters, budget: Option<usize>) -> Vec<String> {
    // Line 1 — what the model holds: the context window fill, then the model
    // it belongs to (whose window is the denominator), the branch, and the
    // permission mode.
    let pct = (m.used * 100)
        .checked_div(m.window)
        .map_or(0, |p| p.min(100));
    let figure = format!("{} / {}", human_tokens(m.used), human_tokens(m.window));
    let pct_text = format!("({pct}%)");
    let mut context = vec![Seg::new(
        format!("🧭 context {figure} {pct_text}"),
        format!(
            "{} {} {}",
            ui.dim("🧭 context"),
            ui.cream(&figure),
            paint_pct(ui, pct, &pct_text)
        ),
        0,
    )];
    if m.compactions > 0 {
        let text = format!("compacted {}×", m.compactions);
        context.push(Seg::new(text.clone(), ui.dim(&text), 4));
    }
    context.push(match m.stage.map(|tags| tags.stage.as_str()) {
        Some(stage) => Seg::new(
            format!("{stage}: {}", m.model),
            format!("{}{} {}", ui.brown(stage), ui.dim(":"), ui.accent(m.model)),
            1,
        ),
        None => Seg::new(m.model, ui.accent(m.model), 1),
    });
    if let Some(branch) = &m.branch {
        let text = format!("⎇ {branch}");
        context.push(Seg::new(text.clone(), ui.dim(&text), 2));
    }
    if let Some(mode) = m.mode {
        context.push(Seg::new(mode, ui.dim(mode), 3));
    }

    // Line 2 — what the session cost, subagents included, and how fast it is
    // going. A model with no published rate adds no price, so a missing price
    // is never mistaken for a free one.
    let total = human_tokens(m.spend.total_tokens());
    let mut spend = vec![Seg::new(
        format!("📊 {total} tokens used"),
        format!(
            "{} {} {}",
            ui.dim("📊"),
            ui.cream(&total),
            ui.dim("tokens used")
        ),
        0,
    )];
    if let Some(price) = m.spend.price.label() {
        let styled = if m.spend.price.is_complete() {
            ui.accent(&price)
        } else {
            ui.brown(&price)
        };
        spend.push(Seg::new(price, styled, 1));
    } else if m.local {
        // A local model has no rate because it costs nothing: say so.
        let free = "free · local";
        spend.push(Seg::new(free, ui.green(free), 1));
    }
    if let Some((plain, styled)) = &m.speed {
        spend.push(Seg::new(plain.clone(), styled.clone(), 2));
    }
    if let Some(saved) = m.savings.and_then(|s| s.segment(m.spend.prompt_rate())) {
        spend.push(Seg::new(saved.clone(), ui.dim(&saved), 3));
    }

    let mut lines = vec![fit(context, budget), fit(spend, budget)];
    // Memory gets its own line, so a warning is never dropped to make room
    // for the spend.
    if let Some((plain, styled)) = &m.memory {
        lines.push(fit(
            vec![Seg::new(plain.clone(), styled.clone(), 0)],
            budget,
        ));
    }
    lines
}

/// The context percentage, colored by how much room is left: normal below 60%,
/// a warning through 85%, red above it — so a context about to compact is
/// visible from across the room.
fn paint_pct(ui: &Ui, pct: usize, text: &str) -> String {
    match pct {
        0..=59 => ui.dim(text),
        60..=85 => ui.brown(text),
        _ => ui.red(text),
    }
}

/// Columns available to a meter line, or `None` when the width is unknown
/// (output isn't a terminal) — in which case nothing is dropped, since a
/// guessed width would silently hide real figures.
///
/// A running turn prefixes the first line with its spinner + timer
/// ([`TURN_INDICATOR_CELLS`]), so that much is reserved up front rather than
/// letting the indicator push the line past the right edge.
fn meter_budget() -> Option<usize> {
    if !std::io::IsTerminal::is_terminal(&std::io::stdout()) {
        return None;
    }
    crossterm::terminal::size()
        .ok()
        .map(|(cols, _)| (cols as usize).saturating_sub(TURN_INDICATOR_CELLS))
        .filter(|w| *w > 0)
}

/// Cells reserved on the meter line for the running turn's `⠋ 123s ` prefix.
pub(crate) const TURN_INDICATOR_CELLS: usize = 10;

/// How long a resolved git branch is trusted before re-reading `.git/HEAD`.
const BRANCH_TTL: std::time::Duration = std::time::Duration::from_secs(2);

/// The branch shown on the meter line, cached for [`BRANCH_TTL`] so a meter
/// rebuilt on every `Usage` event doesn't stat the repo each time.
fn git_branch() -> Option<String> {
    static CACHE: std::sync::Mutex<Option<(std::time::Instant, Option<String>)>> =
        std::sync::Mutex::new(None);
    let mut cache = CACHE.lock().expect("branch cache poisoned");
    if let Some((at, branch)) = cache.as_ref() {
        if at.elapsed() < BRANCH_TTL {
            return branch.clone();
        }
    }
    let branch = std::env::current_dir().ok().and_then(|d| read_branch(&d));
    *cache = Some((std::time::Instant::now(), branch.clone()));
    branch
}

/// Read the checked-out branch by walking up from `start` for a `.git`, then
/// parsing its `HEAD` — a couple of file reads, no `git` subprocess, because
/// this runs on the meter's refresh path. A detached HEAD reports its short
/// sha; anything unreadable reports `None`.
fn read_branch(start: &std::path::Path) -> Option<String> {
    let git = start
        .ancestors()
        .map(|d| d.join(".git"))
        .find(|p| p.exists())?;
    // A worktree/submodule `.git` is a file pointing at the real git dir.
    let git = if git.is_file() {
        let text = std::fs::read_to_string(&git).ok()?;
        let target = text.trim().strip_prefix("gitdir:")?.trim();
        let target = std::path::Path::new(target);
        if target.is_absolute() {
            target.to_path_buf()
        } else {
            git.parent()?.join(target)
        }
    } else {
        git
    };
    let head = std::fs::read_to_string(git.join("HEAD")).ok()?;
    let head = head.trim();
    Some(match head.strip_prefix("ref: ") {
        Some(r) => r.rsplit('/').next().unwrap_or(r).to_string(),
        None => head.chars().take(7).collect(),
    })
}

/// The permission mode last seen on the agent, for the meter line.
///
/// The mode lives on the agent's gate, but the meter is also rebuilt from
/// mid-turn `Usage` events that carry only token figures — so
/// [`MeterFacts::of`] records it here as it passes, and the figures-only
/// path reads it back. The mode can only change between turns (`/permissions`),
/// so the remembered value is never stale on screen.
fn remember_permission_mode(agent: &Agent) {
    // Plan mode outranks the mode on the meter, as it does at the gate.
    let mode = if agent.permission_gate().is_some_and(|g| g.plan_mode()) {
        "plan"
    } else {
        agent
            .permission_gate()
            .map(|g| g.mode())
            .unwrap_or_else(|| {
                harness_permissions::policy::load_global()
                    .mode
                    .unwrap_or_default()
            })
            .display_name()
    };
    *MODE.lock().expect("permission mode poisoned") = Some(mode);
}

fn permission_mode() -> Option<&'static str> {
    *MODE.lock().expect("permission mode poisoned")
}

static MODE: std::sync::Mutex<Option<&'static str>> = std::sync::Mutex::new(None);

/// Human-friendly token count: `980`, `12.3k`, `1.2M`.
// Token counts render identically everywhere; the shared formatter lives in
// harness-core and is re-exported here for the CLI's meters and lanes.
pub(crate) use harness_core::fmt::human_tokens;

#[cfg(test)]
mod tests {
    use super::{
        ends_mid_turn, meter_lines, read_branch, retry_notice, seed_retry, turn_failure_lines,
        MeterFacts, Meters,
    };
    use crate::spend::{live_spend, Ledger, Tokens};
    use crate::theme::Ui;
    use harness_agent::AgentError;
    use harness_llm::{ChatMessage, LlmError};

    fn plain_ui() -> Ui {
        Ui::with(false, std::sync::Arc::new(harness_theme::Theme::default()))
    }

    #[test]
    fn trailer_shows_context_fill_and_totals_that_climb() {
        use harness_local::source::ModelPricing;
        // Prime the cache so the trailer can price this model.
        crate::pricing::seed_for_test(
            "live-meter-model",
            Some(ModelPricing {
                input_cost_per_token: 0.000_003,
                output_cost_per_token: 0.000_015,
                cached_input_cost_per_token: None,
            }),
        );
        let ui = plain_ui();

        // A mid-turn snapshot: 50k of a 200k window; 40k in + 10k out so far.
        let mut facts = MeterFacts {
            model: "live-meter-model".to_string(),
            stage: None,
            window: 200_000,
            context_tokens: 50_000,
            prompt_tokens: 40_000,
            completion_tokens: 10_000,
            ledger: None,
            prior: Tokens::default(),
            last_speed: None,
            savings: None,
            compactions: 0,
        };
        let lines = facts.lines(&ui);
        assert_eq!(lines.len(), 2, "context, spend: {lines:?}");
        assert!(!lines[1].contains('⚡'), "nothing timed yet: {lines:?}");
        let (ctx, usage) = (&lines[0], &lines[1]);

        // Line 1 — the context-window fill and the model it belongs to.
        assert!(ctx.contains("50.0k / 200.0k"), "context: {ctx}");
        assert!(ctx.contains("(25%)"), "percent: {ctx}");
        assert!(ctx.contains("live-meter-model"), "model: {ctx}");

        // Line 2 — the total (40k in + 10k out) and its cost, without the
        // breakdown and rates behind them.
        assert!(usage.contains("50.0k tokens used"), "total: {usage}");
        // 40k * 3e-6 + 10k * 15e-6 = 0.12 + 0.15 = 0.27
        assert!(usage.contains("$0.27"), "cost: {usage}");
        assert!(!usage.contains("/M"), "rates live in /model: {usage}");
        // The context fill and the total are distinct figures, not conflated.
        assert!(
            !ctx.contains("tokens used"),
            "fill leaked into line 1: {ctx}"
        );

        // A later snapshot in the same turn climbs — the whole point of wiring
        // Usage events through: more context, more tokens, higher cost.
        facts.context_tokens = 120_000;
        facts.prompt_tokens = 100_000;
        facts.completion_tokens = 40_000;
        let later = facts.lines(&ui);
        assert!(later[0].contains("120.0k / 200.0k"), "context: {later:?}");
        assert!(later[0].contains("(60%)"), "percent: {later:?}");
        assert!(later[1].contains("140.0k tokens used"), "total: {later:?}");
        // 100k * 3e-6 + 40k * 15e-6 = 0.30 + 0.60 = 0.90
        assert!(later[1].contains("$0.90"), "cost: {later:?}");
    }

    fn meters<'a>(used: usize, model: &'a str) -> Meters<'a> {
        Meters {
            model,
            stage: None,
            used,
            window: 200_000,
            spend: live_spend(model, Tokens::new(40_000, 10_000)),
            branch: Some("wagon-trail".to_string()),
            mode: Some("cautious"),
            speed: None,
            memory: None,
            local: false,
            savings: None,
            compactions: 0,
        }
    }

    #[test]
    fn a_combo_chat_names_the_stage_its_model_is_on() {
        let ui = plain_ui();
        let mut m = meters(1_000, "planner");
        assert!(!meter_lines(&ui, &m, None)[0].contains(" on "));
        let tags = harness_agent::UsageTags {
            combo: "frugal".into(),
            stage: "plan".into(),
        };
        m.stage = Some(&tags);
        let wide = meter_lines(&ui, &m, None);
        assert!(
            !wide[0].contains("combo frugal"),
            "the combo name is not pinned: {wide:?}"
        );
        assert!(
            wide[0].contains("· plan: planner ·"),
            "the stage and model stay: {wide:?}"
        );
        let styled = Ui::with(true, std::sync::Arc::new(harness_theme::Theme::default()));
        let styled_line = meter_lines(&styled, &m, None).remove(0);
        assert_eq!(
            crate::width::display_width(&styled_line),
            crate::width::str_width(&wide[0]),
            "styled and plain segments paint the same text"
        );
        let expected = "  🧭 context 1.0k / 200.0k (0%) · plan: planner · ⎇ wagon-trail · cautious";
        let fitted = meter_lines(&ui, &m, Some(crate::width::str_width(expected)));
        assert!(
            fitted[0].contains("plan: planner"),
            "the active model survives a tight fit: {fitted:?}"
        );
        assert!(!fitted[0].contains("combo"), "no combo segment: {fitted:?}");
    }

    #[test]
    fn a_local_model_reads_as_free() {
        let ui = plain_ui();
        let mut m = meters(1_000, "gemma-4-26b-a4b-it-gguf-q3-k-m");
        m.local = true;
        let lines = meter_lines(&ui, &m, None);
        assert!(lines[1].contains("free · local"), "{lines:?}");
        assert!(!lines[1].contains("no rate"), "{lines:?}");
    }

    #[test]
    fn memory_gets_its_own_line_that_a_narrow_terminal_never_drops() {
        let ui = plain_ui();
        let mut m = meters(1_000, "local-model");
        m.speed = Some(("⚡ 45 tok/s".into(), "⚡ 45 tok/s".into()));
        m.memory = Some((
            "🧠 30.1/36.0 GB · local 13.2 GB".into(),
            "🧠 30.1/36.0 GB · local 13.2 GB".into(),
        ));
        let wide = meter_lines(&ui, &m, None);
        assert!(
            wide[2].contains("🧠 30.1/36.0 GB") && wide[1].contains("45 tok/s"),
            "{wide:?}"
        );
        let narrow = meter_lines(&ui, &m, Some(28));
        assert!(narrow[2].contains("🧠"), "memory stays: {narrow:?}");
        assert!(!narrow[1].contains("tok/s"), "speed gives way: {narrow:?}");
    }

    #[test]
    fn an_idle_meter_shows_the_last_calls_speed_and_a_live_gauge_outranks_it() {
        let ui = plain_ui();
        let reading = |tokens, done| harness_agent::Throughput {
            model: "m".into(),
            output_tokens: tokens,
            decode_ms: 10_000,
            ttft_ms: 1_200,
            exact: done,
            done,
        };
        let facts = MeterFacts {
            model: "m".to_string(),
            stage: None,
            window: 200_000,
            context_tokens: 1_000,
            prompt_tokens: 1_000,
            completion_tokens: 446,
            ledger: None,
            prior: Tokens::default(),
            last_speed: Some(reading(446, true)),
            savings: None,
            compactions: 0,
        };
        let idle = facts.lines(&ui);
        assert!(
            idle[1].ends_with("⚡ 44.6 tok/s"),
            "settled speed at idle: {idle:?}"
        );
        let mut live = crate::speed::SpeedGauge::default();
        live.record(&reading(120, false));
        let streaming = facts.lines_with(&ui, &live);
        assert!(
            streaming[1].contains("⚡ 12.0 tok/s"),
            "live wins: {streaming:?}"
        );
    }

    #[test]
    fn the_lines_read_context_then_spend_then_speed() {
        let ui = Ui::plain();
        let speed = "⚡ 44.6 tok/s".to_string();
        let timed = Meters {
            speed: Some((speed.clone(), speed.clone())),
            ..meters(50_000, "claude-opus-4-8")
        };
        let lines = meter_lines(&ui, &timed, None);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].contains("🧭 context"), "context first: {lines:?}");
        assert!(lines[1].contains("tokens used"), "spend second: {lines:?}");
        assert!(lines[1].ends_with(&speed), "speed last: {lines:?}");
    }

    #[test]
    fn compactions_sit_beside_the_context_fill_and_give_way_first() {
        let ui = plain_ui();
        let mut m = meters(50_000, "m");
        assert!(!meter_lines(&ui, &m, None)[0].contains("compacted"));
        m.compactions = 2;
        let wide = meter_lines(&ui, &m, None);
        assert!(wide[0].contains("(25%) · compacted 2× · m"), "{wide:?}");
        let full = crate::width::str_width(&wide[0]);
        let narrow = meter_lines(&ui, &m, Some(full - 1));
        assert!(!narrow[0].contains("compacted"), "{narrow:?}");
        assert!(narrow[0].contains("cautious"), "{narrow:?}");
    }

    #[test]
    fn compression_savings_ride_the_spend_line_once_there_are_any() {
        // `meter-savings-model` has no rate, so the segment counts tokens.
        let ui = plain_ui();
        let with = |audit, tokens| Meters {
            savings: Some(super::Savings { audit, tokens }),
            ..meters(50_000, "meter-savings-model")
        };
        let saved = meter_lines(&ui, &with(false, 12_300), None);
        assert!(saved[1].ends_with("⊙ saved ~12.3k tokens"), "{saved:?}");
        let audit = meter_lines(&ui, &with(true, 900), None);
        assert!(
            !audit.concat().contains('⊙'),
            "audit is not pinned: {audit:?}"
        );
        let nothing = meter_lines(&ui, &with(true, 0), None);
        assert!(!nothing.concat().contains('⊙'), "no ~0 noise: {nothing:?}");
        let off = meter_lines(&ui, &meters(50_000, "meter-savings-model"), None);
        assert!(!off.concat().contains('⊙'), "off has no savings: {off:?}");
    }

    #[test]
    fn compression_savings_are_priced_at_the_sessions_own_prompt_rate() {
        let audit = super::Savings {
            audit: true,
            tokens: 20_000_000,
        };
        assert_eq!(
            audit.segment(Some(0.000_000_4)),
            None,
            "audit does not pin hypothetical savings"
        );
        let on = super::Savings {
            audit: false,
            tokens: 20_000_000,
        };
        // 20M tokens at a cache-heavy $0.40/M: $8, not the $60 a $3/M list
        // rate would claim.
        assert_eq!(
            on.segment(Some(0.000_000_4)).as_deref(),
            Some("⊙ saved ~$8.00 (20.0M tokens)")
        );
        // A saving too small to show in dollars falls back to tokens rather
        // than reading as free.
        let tiny = super::Savings {
            audit: false,
            tokens: 10,
        };
        assert_eq!(
            tiny.segment(Some(1e-9)).as_deref(),
            Some("⊙ saved ~10 tokens")
        );
    }

    #[test]
    fn the_trailer_names_a_model_with_no_published_rate() {
        // A model the endpoint's catalog doesn't price (a local hub's own
        // model, a custom endpoint): the price segment says why there is no
        // figure instead of quietly disappearing — a missing price must never
        // read as a free session. Seeding a *different* model first makes the
        // cache warm, so this is "no rate", not "not fetched yet".
        crate::pricing::seed_for_test(
            "meter-warmer-model",
            Some(harness_local::source::ModelPricing {
                input_cost_per_token: 0.000_001,
                output_cost_per_token: 0.000_002,
                cached_input_cost_per_token: None,
            }),
        );
        let ui = plain_ui();
        let lines = meter_lines(&ui, &meters(50_000, "gpt-6-1-sol"), None);
        assert!(lines[1].contains("50.0k tokens used"), "totals: {lines:?}");
        assert!(
            !lines[1].contains("no rate"),
            "an unpriced model adds no price segment: {lines:?}"
        );
        assert!(!lines[1].contains('$'), "no phantom dollars: {lines:?}");
        assert!(!lines.concat().contains("/M"), "no phantom rate: {lines:?}");
    }

    #[test]
    fn the_trailer_prices_the_whole_session_tree() {
        use harness_store::{HistoryStore, SessionMeta, UsageDetail};
        // The root on one model, a spawned lane on a cheaper one: the trailer
        // reads the ledger, so both the tokens and the dollars cover the whole
        // tree — the same figure the desktop meter shows — not just the root's
        // own counters.
        crate::pricing::seed_for_test(
            "tree-root-model",
            Some(harness_local::source::ModelPricing {
                input_cost_per_token: 0.000_003,
                output_cost_per_token: 0.000_015,
                cached_input_cost_per_token: None,
            }),
        );
        crate::pricing::seed_for_test(
            "tree-lane-model",
            Some(harness_local::source::ModelPricing {
                input_cost_per_token: 0.000_001,
                output_cost_per_token: 0.000_002,
                cached_input_cost_per_token: None,
            }),
        );
        let store = std::sync::Arc::new(HistoryStore::open_in_memory().unwrap());
        let root = store.create_session(&SessionMeta::default()).unwrap();
        let lane = store
            .create_session(&SessionMeta {
                parent_session: root.clone(),
                ..Default::default()
            })
            .unwrap();
        let record = |session: &str, model: &str, prompt: usize, completion: usize| {
            store
                .record_model_usage_detailed(
                    model,
                    "oxen_cloud",
                    prompt,
                    completion,
                    &UsageDetail {
                        session_id: session,
                        kind: "turn",
                        ..Default::default()
                    },
                )
                .unwrap();
        };
        let ui = plain_ui();
        let mut facts = MeterFacts {
            model: "tree-root-model".to_string(),
            stage: None,
            window: 200_000,
            context_tokens: 50_000,
            prompt_tokens: 40_000,
            completion_tokens: 10_000,
            ledger: Some(Ledger::new(store.clone(), root.clone())),
            prior: Tokens::default(),
            last_speed: None,
            savings: None,
            compactions: 0,
        };

        // Before the first call lands in the ledger, the root's own counters
        // are the token count, but a call in flight has no price yet: only
        // its reply says how much of the prompt was a cache hit.
        let early = facts.lines(&ui);
        assert!(early[1].contains("50.0k tokens used"), "{early:?}");
        assert!(!early[1].contains("$0."), "{early:?}");

        // Once the ledger has the root's call and a lane's, the tree is
        // what's reported: 50k + 105k tokens, $0.27 + $0.11.
        record(&root, "tree-root-model", 40_000, 10_000);
        record(&lane, "tree-lane-model", 100_000, 5_000);
        let tree = facts.lines(&ui);
        assert!(
            tree[1].contains("155.0k tokens used"),
            "tree total: {tree:?}"
        );
        assert!(tree[1].contains("$0.38"), "tree price: {tree:?}");
        // Line 1 still describes the root: its model, its context fill.
        assert!(tree[0].contains("tree-root-model"), "{tree:?}");
        assert!(tree[0].contains("50.0k / 200.0k"), "{tree:?}");

        // The root sends its next request: the agent counts the prompt at
        // once, the ledger only when the reply settles. The tokens climb by
        // the lead at once; the price waits for the settled call, so it
        // never shows a full-rate guess that a cache hit then takes back.
        facts.prompt_tokens = 60_000;
        let climbing = facts.lines(&ui);
        assert!(climbing[1].contains("175.0k tokens used"), "{climbing:?}");
        assert!(climbing[1].contains("$0.38"), "{climbing:?}");

        // A resumed session: the root's rows predate this run's counters.
        // What they held when the meters were armed is history, not a call
        // in flight, so a fresh run reports the tree — and nothing twice.
        let resumed = MeterFacts {
            prompt_tokens: 0,
            completion_tokens: 0,
            prior: Tokens::new(40_000, 10_000),
            last_speed: None,
            ..facts.clone()
        };
        let lines = resumed.lines(&ui);
        assert!(lines[1].contains("155.0k tokens used"), "{lines:?}");
        assert!(lines[1].contains("$0.38"), "{lines:?}");
    }

    #[test]
    fn the_meter_reports_branch_and_permission_mode() {
        let ui = plain_ui();
        let lines = meter_lines(&ui, &meters(50_000, "meter-facts-model"), None);
        // Where you are and how much rope the agent has, on the same glance as
        // how full the context is.
        assert!(lines[0].contains("⎇ wagon-trail"), "branch: {lines:?}");
        assert!(lines[0].contains("cautious"), "mode: {lines:?}");
        assert!(lines[0].contains("(25%)"), "fill: {lines:?}");

        // Neither is invented when there's nothing to report.
        let bare = Meters {
            branch: None,
            mode: None,
            ..meters(50_000, "meter-facts-model")
        };
        let lines = meter_lines(&ui, &bare, None);
        assert!(!lines[0].contains("⎇"), "phantom branch: {lines:?}");
        assert!(!lines[0].contains("cautious"), "phantom mode: {lines:?}");
    }

    #[test]
    fn the_context_percentage_is_colored_by_how_full_it_is() {
        let ui = Ui::with(true, std::sync::Arc::new(harness_theme::Theme::default()));
        // The percentage carries its own color; the same three thresholds a
        // reader learns once — comfortable, filling up, about to compact.
        let color_of = |used: usize| -> String {
            let line = meter_lines(&ui, &meters(used, "meter-color-model"), None).remove(0);
            let at = line.find("(").expect("a percentage");
            let start = line[..at].rfind("\x1b[").expect("a color before it");
            line[start..at].to_string()
        };
        let normal = color_of(40_000); // 20%
        let warn = color_of(140_000); // 70%
        let danger = color_of(190_000); // 95%
        assert_ne!(normal, warn, "a filling context must change color");
        assert_ne!(warn, danger, "a nearly-full context must change again");
        // …and the danger color is the palette's own alarm color.
        assert!(
            danger.contains(ui.red("x").trim_end_matches("x\x1b[0m")),
            "danger must be the red slot: {danger}"
        );
    }

    #[test]
    fn a_narrow_terminal_sheds_the_speed_then_the_price() {
        use harness_local::source::ModelPricing;
        crate::pricing::seed_for_test(
            "meter-width-model",
            Some(ModelPricing {
                input_cost_per_token: 0.000_003,
                output_cost_per_token: 0.000_015,
                cached_input_cost_per_token: None,
            }),
        );
        let ui = plain_ui();
        let mut m = meters(50_000, "meter-width-model");
        m.speed = Some(("⚡ 45 tok/s".into(), "⚡ 45 tok/s".into()));
        let width = |lines: &[String]| {
            lines
                .iter()
                .map(|l| crate::width::str_width(l))
                .max()
                .unwrap()
        };

        // Wide enough for everything.
        let full = meter_lines(&ui, &m, Some(200));
        assert!(full[1].contains("45 tok/s"), "speed: {full:?}");
        assert!(full[1].contains("$0.27"), "cost: {full:?}");

        // Squeezed: both lines stay inside the width, and the speed gives way
        // before the running cost.
        let tight = meter_lines(&ui, &m, Some(40));
        assert!(width(&tight) <= 40, "over width: {tight:?}");
        assert!(!tight[1].contains("tok/s"), "speed goes first: {tight:?}");
        assert!(tight[1].contains("$0.27"), "cost outlives it: {tight:?}");
        let roomier = meter_lines(&ui, &m, Some(60));
        assert!(
            roomier[0].contains("meter-width-model"),
            "the model stays: {roomier:?}"
        );
        let tighter = meter_lines(&ui, &m, Some(27));
        assert!(!tighter[1].contains("$0.27"), "then the price: {tighter:?}");
        // The context fill itself survives every squeeze.
        assert!(tighter[0].contains("🧭 context"), "fill lost: {tighter:?}");
        assert!(
            tighter[1].contains("tokens used"),
            "totals lost: {tighter:?}"
        );

        // Brutally narrow: only the un-droppable core is left.
        let squeezed = meter_lines(&ui, &m, Some(20));
        assert!(squeezed[0].contains("(25%)"), "fill lost: {squeezed:?}");
        assert!(
            !squeezed[0].contains("meter-width-model"),
            "model should give way: {squeezed:?}"
        );
    }

    #[test]
    fn read_branch_reads_head_without_shelling_out_to_git() {
        let dir = tempfile::tempdir().unwrap();
        let git = dir.path().join(".git");
        std::fs::create_dir_all(&git).unwrap();

        // The ordinary case: HEAD points at a branch ref.
        std::fs::write(git.join("HEAD"), "ref: refs/heads/feature/wagon\n").unwrap();
        assert_eq!(read_branch(dir.path()).as_deref(), Some("wagon"));

        // From a subdirectory, the walk up still finds the repo.
        let deep = dir.path().join("crates/harness-cli");
        std::fs::create_dir_all(&deep).unwrap();
        assert_eq!(read_branch(&deep).as_deref(), Some("wagon"));

        // A detached HEAD (mid-rebase, a checked-out tag) labels itself with
        // the short sha rather than lying about a branch.
        std::fs::write(
            git.join("HEAD"),
            "9f1c0de6b3a2f4c5d6e7f8091a2b3c4d5e6f7081\n",
        )
        .unwrap();
        assert_eq!(read_branch(dir.path()).as_deref(), Some("9f1c0de"));

        // A worktree/submodule `.git` file points at the real git dir.
        let wt = tempfile::tempdir().unwrap();
        std::fs::write(
            wt.path().join(".git"),
            format!("gitdir: {}\n", git.display()),
        )
        .unwrap();
        assert_eq!(read_branch(wt.path()).as_deref(), Some("9f1c0de"));

        // Not a repo at all: nothing to show, and no panic.
        let bare = tempfile::tempdir().unwrap();
        assert_eq!(read_branch(bare.path()), None);
    }

    #[test]
    fn ends_mid_turn_flags_dangling_user_and_tool_messages() {
        // Ends on a user message: the reply never arrived → retryable.
        let dangling_user = vec![ChatMessage::system("s"), ChatMessage::user("hi")];
        assert!(ends_mid_turn(&dangling_user));

        // Ends on a tool result the model never reacted to → retryable.
        let dangling_tool = vec![
            ChatMessage::user("hi"),
            ChatMessage::tool_result("t1", "output".to_string()),
        ];
        assert!(ends_mid_turn(&dangling_tool));

        // A settled conversation (assistant spoke last) has nothing to retry.
        let settled = vec![ChatMessage::user("hi"), ChatMessage::assistant("hello")];
        assert!(!ends_mid_turn(&settled));
        assert!(!ends_mid_turn(&[]));
    }

    #[test]
    fn seed_retry_only_for_dangling_retryable_failures() {
        let dangling = vec![ChatMessage::system("s"), ChatMessage::user("hi")];
        let settled = vec![ChatMessage::user("hi"), ChatMessage::assistant("done")];
        let exhausted = AgentError::RetriesExhausted {
            attempts: 4,
            model: "claude-opus-4-8".into(),
            endpoint: "https://hub.oxen.ai/api/ai".into(),
            source: Box::new(LlmError::api(502, "The model provider returned an error.")),
        };
        let auth = AgentError::Llm(LlmError::api(401, "Invalid API key"));

        // A dangling turn that died on a provider error → pre-fill /retry.
        assert!(seed_retry(&dangling, &exhausted));
        // A settled conversation has nothing to re-drive.
        assert!(!seed_retry(&settled, &exhausted));
        // Auth failures need /auth first, not a retry.
        assert!(!seed_retry(&dangling, &auth));
    }

    #[test]
    fn an_empty_balance_is_reported_with_where_to_top_up() {
        let store =
            std::sync::Arc::new(harness_store::HistoryStore::open_in_memory().expect("store"));
        let session = store
            .create_session(&Default::default())
            .expect("a session");
        let agent = harness_agent::Agent::new(
            harness_llm::OxenClient::new("https://hub.oxen.ai/api/ai", "k", "m"),
            harness_tools::ToolRegistry::new(),
            store,
            session,
            harness_agent::AgentConfig::default(),
        )
        .expect("an agent");
        let err = AgentError::Llm(LlmError::api(402, "You have run out of credits."));
        let url = "https://www.oxen.ai/ox/settings/billing";

        let lines = turn_failure_lines(&agent, &Ui::plain(), &err, true, Some(url));
        let at = |text: &str| lines.iter().position(|line| line.contains(text));
        let link = at(url).expect("the link");
        assert!(at("run out of credits") < Some(link), "{lines:?}");
        assert!(Some(link) < at("/retry is ready"), "{lines:?}");

        let without = turn_failure_lines(&agent, &Ui::plain(), &err, true, None);
        assert_eq!(without.len(), lines.len() - 1, "{without:?}");
    }

    #[test]
    fn retry_notice_reports_the_upcoming_attempt_and_wait() {
        let notice = retry_notice(1, 4, 2000, "Oxen API error (502): provider error", None);
        assert!(notice.contains("Oxen API error (502)"));
        assert!(notice.contains("retrying in 2s"));
        assert!(notice.contains("attempt 2 of 4"));
    }

    #[test]
    fn retry_notice_reports_a_model_switch_instead_of_a_countdown() {
        // The attempt counter restarts on the new model, so showing "attempt 5
        // of 4" would read as a bug rather than a fallback.
        let notice = retry_notice(4, 4, 0, "Oxen API error (503)", Some("claude-sonnet-5"));
        assert!(notice.contains("continuing on claude-sonnet-5"), "{notice}");
        assert!(!notice.contains("attempt 5"), "{notice}");
        assert!(!notice.contains("retrying in"), "{notice}");
    }
}
