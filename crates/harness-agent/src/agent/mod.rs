//! The [`Agent`] itself: construction, session lifecycle, and accessors.
//!
//! The work is split across child modules, so the agent's fields stay private
//! to this module tree while each concern reads as one file:
//!
//! - [`turn`] — the model/tool loop from a user message to a final reply.
//! - [`call`] — one model call: streaming, retry/fallback, usage, request log.
//! - [`results`] — budgeting, previewing and parking tool output.
//! - [`tools`] — running a single tool call, and the permission gate.
//! - [`compaction`] — keeping the transcript inside the context window.
//! - [`compression`] — the reversible outbound compression wiring.

pub mod advice;
mod assisted;
mod call;
mod compaction;
mod compression;
mod fork;
mod learn;
mod memory;
mod plan_check;
pub use plan_check::PlanVerdict;
mod repair;
mod results;
mod tools;
mod turn;

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use harness_compress::{CcrStore, CompressConfig};
use harness_llm::types::{ChatMessage, ContentPart, MessageContent};
use harness_llm::{
    base64_len, hydrate_content_bounded, Attachment, AttachmentStore, ChatRequest, OxenClient,
    MAX_OUTBOUND_ATTACHMENT_BYTES, MAX_OUTBOUND_ATTACHMENT_PARTS,
};
use harness_store::{HistoryStore, SessionMeta, RULE_HISTORY_STATE};
use harness_tools::ToolRegistry;
use tokio_util::sync::CancellationToken;

use crate::budget;
use crate::config::{AgentConfig, ModelRoles, StageModel, UsageTags};
use crate::error::AgentError;

use self::compression::setup_compression;

/// Narrow a registry to what a detached subagent (a `side_agent`, a fleet
/// lane) may hold. Two tools are stripped:
///
/// - `spawn_agents` — a subagent must not spawn its own fleet, so fan-out is
///   exactly one level deep (no fork bombs, bounded cost).
/// - `ask_user_question` — a subagent has no way to drive the host's single
///   interactive prompt: N lanes asking at once would each block on a modal
///   only one of which can be shown, and since a tool call is awaited without
///   cancellation the un-shown lanes (and the whole turn) would hang forever.
///   Subagents run headless; a question is the orchestrating turn's job.
///
/// Both are host-owned, singular capabilities — this is the
/// one place that decides a subagent can't have them, so `side_agent` and the
/// fleet spawner can't drift on the policy.
pub(crate) fn subagent_tools(mut tools: ToolRegistry) -> ToolRegistry {
    tools.remove(crate::fleet_tool::FLEET_TOOL);
    tools.remove(crate::map_tool::MAP_AGENTS_TOOL);
    tools.remove(crate::lane_tools::SEND_TO_AGENT_TOOL);
    tools.remove(crate::lane_tools::READ_AGENT_TOOL);
    tools.remove(crate::ask_tool::ASK_MODEL_TOOL);
    tools.remove(harness_tools::ASK_USER_TOOL);
    tools
}

/// One source of truth for the request, context meter and compaction.
/// Every change to the enabled registry invalidates the entire block.
struct ToolBlock {
    definitions: Vec<serde_json::Value>,
    chars: usize,
    fingerprint: OnceLock<u64>,
}

impl ToolBlock {
    fn new(tools: &ToolRegistry) -> Self {
        let definitions = tools.definitions();
        let chars = budget::tool_definition_chars(&definitions);
        Self {
            definitions,
            chars,
            fingerprint: OnceLock::new(),
        }
    }

    fn fingerprint(&self) -> u64 {
        *self
            .fingerprint
            .get_or_init(|| crate::cache::hash_tools(&self.definitions))
    }
}

/// A running agent bound to a model, tool set, and history session.
pub struct Agent {
    client: OxenClient,
    tools: ToolRegistry,
    /// Host-enabled capabilities before the current session profile is applied.
    base_tools: ToolRegistry,
    lane_profile: crate::lane_profile::LaneProfile,
    store: Arc<HistoryStore>,
    /// Persistent destination for aggregate usage. Usually the session store;
    /// detached agents keep their transcript in memory but inherit this ledger
    /// so review/fleet calls still count toward all-time model usage.
    usage_store: Arc<HistoryStore>,
    session_id: String,
    config: AgentConfig,
    messages: Vec<ChatMessage>,
    working_memory: memory::WorkingMemory,
    /// Highest verbatim message sequence persisted for this session.
    last_persisted_seq: i64,
    /// Detached agents need a working context, not a second SQLite transcript.
    persist_transcript: bool,
    /// The session whose usage ledger this agent's spend lands in, when it is
    /// not this agent's own (see [`Agent::set_usage_session`]).
    usage_session: Option<String>,
    /// The `seq` of the user message that started the turn now running (or
    /// the last one run): what every usage row of the turn is filed under,
    /// however many messages the turn has persisted since.
    pub(crate) turn_seq: Option<i64>,
    /// The session's own reasoning effort, kept while a combo stage
    /// overrides it so stages that name none (and leaving the combo) get
    /// it back.
    base_effort: Option<Option<String>>,
    /// Model rounds the most recent turn took (see [`Agent::rounds_last_turn`]).
    pub(crate) rounds_last_turn: u32,
    /// Why the most recent turn ended early (see [`TurnStop`]).
    stop: Option<TurnStop>,
    reply_truncated: bool,
    /// Where a snapshot of the transcript goes right before a
    /// `spawn_agents` call runs, so a `fork: true` lane can inherit it
    /// (see [`Agent::set_fork_slot`]).
    fork_slot: Option<crate::fleet_tool::ForkSlot>,
    pub(crate) lane_lifecycle: Option<crate::lane_lifecycle::LaneLifecycle>,
    /// Where attachments are persisted + resolved, derived from
    /// [`AgentConfig::attachment_root`]. `None` inlines attachments instead.
    attachments: Option<AttachmentStore>,
    /// Cumulative estimated tokens sent + generated this run (see [`budget`]).
    tokens_used: usize,
    /// The last timed model call's final speed reading, for idle readouts.
    last_throughput: Option<crate::throughput::Throughput>,
    /// `(model, characters per output token)` from the last exact count,
    /// so live speed estimates match what the endpoint will report.
    output_chars_per_token: Option<(String, f64)>,
    /// Cumulative prompt (input) tokens this run, tracked separately from
    /// completion tokens so cost can be priced at the model's distinct
    /// input/output rates. Sums to `tokens_used` with `completion_tokens_used`.
    prompt_tokens_used: usize,
    /// Cumulative completion (output) tokens this run (see above).
    completion_tokens_used: usize,
    /// Cumulative prompt tokens the provider reported as served from its
    /// prompt cache this run (a subset of `prompt_tokens_used`, billed at the
    /// discounted cache-read rate). 0 until the endpoint reports cache activity.
    cached_prompt_tokens_used: usize,
    /// Cumulative prompt tokens the provider reported writing into its cache
    /// this run (billed at the cache-write premium).
    cache_write_tokens_used: usize,
    /// Fingerprints of the previous request's outbound messages plus its
    /// tool-definition hash, for cache-prefix diffing (see [`crate::cache`]).
    /// In-memory only — diagnostics, not state.
    prev_request_hashes: Vec<u64>,
    prev_tools_hash: Option<u64>,
    tool_block: OnceLock<ToolBlock>,
    /// Cooperative stop signal for the in-flight turn. Replaced per turn (see
    /// [`Agent::set_cancel_token`]) so the host can cancel a streaming response
    /// without holding the agent's lock; a fresh token each turn keeps a prior
    /// turn's cancellation from poisoning the next.
    cancel: CancellationToken,
    /// Multiplier correcting the client-side token estimate toward the real
    /// counts the endpoint reports (`actual_prompt_tokens / estimated`). Starts
    /// at 1.0 and recalibrates after each call that returns usage, so the budget
    /// check (and compaction trigger) track reality rather than the crude
    /// 4-chars-per-token heuristic. Not persisted — re-learned each session.
    token_ratio: f64,
    /// Where compressed-away tool output lives while compression is `On`
    /// (shared with the `retrieve_original` tool). `None` in `Off`/`Audit`.
    ccr: Option<Arc<CcrStore>>,
    /// Compressor tunables (defaults; not yet user-configurable).
    compress_cfg: CompressConfig,
    /// Compressed projections keyed by original hash; avoids reparsing the same
    /// stale JSON/log output on every model call.
    compression_cache: HashMap<String, Option<String>>,
    /// Cumulative estimated tokens saved (`On`) or would-be saved (`Audit`)
    /// by compression this run.
    tokens_saved: usize,
    /// How many times this run's context has been compacted.
    compactions: usize,
    /// The smallest prompt (calibrated tokens) a provider has refused as over
    /// its context window this session: the real window is below it,
    /// whatever the estimate says, so nothing that size is resent.
    refused_prompt_tokens: Option<usize>,
    /// A compaction summary being prepared speculatively in the background
    /// (spawned when the transcript nears the budget, consumed when
    /// compaction actually triggers — see `Agent::maybe_prefire`). `None`
    /// when nothing is in flight.
    prefire: Option<PrefireSummary>,
    /// When the last turn request went to the model, for judging whether the
    /// provider still holds the prefix in its prompt cache.
    last_model_call: Option<std::time::Instant>,
    cache_state: crate::cache::CacheState,
    /// Messages the user sent mid-turn, drained by the turn loop at safe
    /// points (see [`crate::interject`]). Hosts push through a handle cloned
    /// via [`Agent::interjections`] before the turn takes the agent.
    interjections: crate::Interjections,
    /// Corrections that watch the model's stream (see [`crate::rules`]). Empty
    /// unless a host installed some, in which case they cost nothing until one
    /// matches.
    rules: crate::rules::RuleSet,
    /// How often each rule has fired, so a reminder the model has already seen
    /// isn't repeated every round.
    rule_history: crate::rules::RuleHistory,
}

/// Why a turn ended before the model finished on its own. A lane's parent
/// reads this to label the result honestly: a spent wallet and a round cap
/// are different stories.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnStop {
    /// The session's own spend ceiling ([`crate::SessionBudget`]).
    SessionBudget,
    /// The tree wallet every lane of the turn shares ([`crate::TreeBudget`]).
    TreeBudget,
    /// The turn's round cap ([`crate::RoundBudget`]), with the cap it hit.
    RoundBudget(u32),
    /// The model kept asking for identical tool results.
    ToolLoop,
}

/// What one model call cost beyond its token counts: the cache-read/write
/// split the provider reported, wall-clock latency, and retries burned before
/// it landed. Defaults to "nothing observed" for estimate-only paths.
#[derive(Debug, Clone, Default)]
pub(crate) struct CallOutcome {
    /// The request model that produced the accepted answer. Usually the
    /// session model; different after a successful per-call fallback.
    pub(crate) model: Option<String>,
    /// The service tier that answer was billed on: the one the endpoint
    /// reported serving, else the one the request named.
    pub(crate) service_tier: Option<String>,
    pub(crate) cached_prompt_tokens: usize,
    pub(crate) cache_write_tokens: usize,
    pub(crate) latency_ms: Option<u64>,
    pub(crate) retries: u32,
    /// The call's final generation-speed reading, when it generated anything.
    pub(crate) throughput: Option<crate::throughput::Throughput>,
    /// Characters the call generated, for learning the model's token ratio.
    pub(crate) generated_chars: usize,
    /// Characters of earlier reasoning the prompt estimate counted, and those
    /// the accepted request really sent. A fallback model is sent its own, and
    /// a server that refuses reasoning is sent none.
    pub(crate) reasoning_estimated: usize,
    pub(crate) reasoning_sent: usize,
    /// The id this call carries in the usage ledger and the request log.
    /// Minted when the call is ledgered; empty until then.
    pub(crate) request_id: String,
    /// The model the call asked for, when that can differ from the one that
    /// answered (a turn round with fallbacks configured).
    pub(crate) requested_model: Option<String>,
}

impl CallOutcome {
    /// The model responsible for this outcome, or the configured model for
    /// estimate-only paths that never issued a request.
    fn model_or<'a>(&'a self, configured: &'a str) -> &'a str {
        self.model.as_deref().unwrap_or(configured)
    }

    /// The key this outcome's spend is ledgered and priced under: the
    /// answering model, tagged with its service tier when it ran on one.
    fn billing_key(&self, configured: &str) -> String {
        harness_core::billing_key(self.model_or(configured), self.service_tier.as_deref())
    }
}

/// A fresh id for one model call: the same value goes on the call's usage
/// row and its request-log line, so either can be found from the other.
/// Unique across processes sharing a ledger (time, pid, a counter).
pub(crate) fn new_request_id() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("req-{millis:x}-{:x}-{n:x}", std::process::id())
}

/// A speculative compaction summary in flight (see [`Agent`]'s `prefire`).
pub(crate) struct PrefireSummary {
    /// Exclusive end of the message prefix the summary covers (a user-turn
    /// boundary at spawn time).
    pub(crate) cut: usize,
    /// Estimated input tokens of the summarization call, so its spend is
    /// accounted even when the provider reports no usage or the summary is
    /// discarded (the request hit the provider either way).
    pub(crate) prompt_estimate: usize,
    /// The background summarization task.
    pub(crate) handle: tokio::task::JoinHandle<compaction::SummaryRun>,
}

enum StoredAs {
    Normal,
    Synthetic,
    FailedTool,
}

impl Agent {
    pub(crate) fn history_store(&self) -> &Arc<HistoryStore> {
        &self.store
    }

    pub(crate) fn make_tool_less(&mut self, system: &str) {
        self.base_tools = ToolRegistry::new();
        self.tools = self.base_tools.clone();
        self.invalidate_tool_cache();
        self.config.system_prompt = Some(system.to_string());
        self.messages.retain(|m| m.role != "system");
        self.messages
            .insert(0, ChatMessage::system(system.to_string()));
    }
    /// Construct an agent. Seeds the transcript with the system prompt (if any)
    /// and persists it to the session.
    pub fn new(
        client: OxenClient,
        tools: ToolRegistry,
        store: Arc<HistoryStore>,
        session_id: String,
        config: AgentConfig,
    ) -> Result<Self, AgentError> {
        Self::new_with(client, tools, store, session_id, config, true)
    }

    /// [`Self::new`] with a say in whether the system prompt is written to
    /// the store. A chat persists it (its transcript must stand alone); a
    /// subagent lane doesn't — sixty-four lanes of one `map_agents` call
    /// would write the same ten-thousand-character prompt sixty-four times,
    /// and a resumed lane re-seeds it from its config instead (see
    /// [`Self::resume_from_store`]).
    pub fn new_with(
        client: OxenClient,
        mut tools: ToolRegistry,
        store: Arc<HistoryStore>,
        session_id: String,
        config: AgentConfig,
        persist_system_prompt: bool,
    ) -> Result<Self, AgentError> {
        let mut messages = Vec::new();
        let mut last_persisted_seq = -1;
        if let Some(prompt) = &config.system_prompt {
            let system = ChatMessage::system(prompt.clone());
            if persist_system_prompt {
                last_persisted_seq = store.append_message(&session_id, &system)?;
            }
            messages.push(system);
        }
        let attachments = config.attachment_root.clone().map(AttachmentStore::new);
        let ccr = setup_compression(&config, &mut tools);
        let lane_profile = crate::lane_profile::LaneProfile::load(&store, &session_id)?;
        let base_tools = tools;
        let tools = lane_profile.filter(base_tools.clone());
        let steer = tools.steer_notifier();
        Ok(Self {
            client,
            tools,
            base_tools,
            lane_profile,
            usage_store: store.clone(),
            store,
            session_id,
            config,
            messages,
            working_memory: Default::default(),
            last_persisted_seq,
            persist_transcript: true,
            usage_session: None,
            turn_seq: None,
            base_effort: None,
            rounds_last_turn: 0,
            stop: None,
            reply_truncated: false,
            fork_slot: None,
            lane_lifecycle: None,
            attachments,
            tokens_used: 0,
            prompt_tokens_used: 0,
            completion_tokens_used: 0,
            cached_prompt_tokens_used: 0,
            cache_write_tokens_used: 0,
            last_throughput: None,
            output_chars_per_token: None,
            prev_request_hashes: Vec::new(),
            prev_tools_hash: None,
            tool_block: OnceLock::new(),
            cancel: CancellationToken::new(),
            token_ratio: 1.0,
            ccr,
            compress_cfg: CompressConfig::default(),
            compression_cache: HashMap::new(),
            tokens_saved: 0,
            compactions: 0,
            refused_prompt_tokens: None,
            prefire: None,
            last_model_call: None,
            cache_state: Default::default(),
            interjections: crate::Interjections::with_notifier(steer),
            rules: crate::rules::RuleSet::default(),
            rule_history: crate::rules::RuleHistory::default(),
        })
    }

    /// Resume an existing session: load its persisted transcript from the store
    /// into memory so subsequent turns continue the same conversation.
    ///
    /// Unlike [`Agent::new`], this seeds no system prompt and persists nothing —
    /// the history (including the original system prompt) already lives in the
    /// store and is appended to from where it left off.
    pub fn resume_from_store(
        client: OxenClient,
        mut tools: ToolRegistry,
        store: Arc<HistoryStore>,
        session_id: String,
        config: AgentConfig,
    ) -> Result<Self, AgentError> {
        let (through_seq, mut messages) = store
            .context_snapshot::<Vec<ChatMessage>>(&session_id)?
            .unwrap_or((-1, Vec::new()));
        let later = store.messages_typed_after::<ChatMessage>(&session_id, through_seq)?;
        let last_persisted_seq = through_seq + later.len() as i64;
        messages.extend(later);
        // A transcript written without its system prompt (a lane's) gets the
        // prompt its config carries, in memory only, like the first time.
        if !messages.first().is_some_and(|m| m.role == "system") {
            if let Some(prompt) = &config.system_prompt {
                messages.insert(0, ChatMessage::system(prompt.clone()));
            }
        }
        let attachments = config.attachment_root.clone().map(AttachmentStore::new);
        let ccr = setup_compression(&config, &mut tools);
        let lane_profile = crate::lane_profile::LaneProfile::load(&store, &session_id)?;
        let base_tools = tools;
        let tools = lane_profile.filter(base_tools.clone());
        // Seed the cumulative count from the loaded transcript so a resumed
        // session's dashboard reflects prior usage instead of starting at 0.
        let tool_block = ToolBlock::new(&tools);
        let tokens_used =
            budget::estimate_prompt_tokens_with_tool_chars(&messages, tool_block.chars);
        let rule_history = store
            .session_state(&session_id, RULE_HISTORY_STATE)?
            .unwrap_or_default();
        let steer = tools.steer_notifier();
        let mut agent = Self {
            client,
            tools,
            base_tools,
            lane_profile,
            usage_store: store.clone(),
            store,
            session_id,
            config,
            messages,
            working_memory: Default::default(),
            last_persisted_seq,
            persist_transcript: true,
            usage_session: None,
            turn_seq: None,
            base_effort: None,
            rounds_last_turn: 0,
            stop: None,
            reply_truncated: false,
            fork_slot: None,
            lane_lifecycle: None,
            attachments,
            tokens_used,
            // The split input/output counters price only tokens we actually
            // observe flowing this run; we can't reliably split a whole-transcript
            // estimate into prompt vs completion, so they start at 0 on resume.
            prompt_tokens_used: 0,
            completion_tokens_used: 0,
            cached_prompt_tokens_used: 0,
            cache_write_tokens_used: 0,
            last_throughput: None,
            output_chars_per_token: None,
            prev_request_hashes: Vec::new(),
            prev_tools_hash: None,
            tool_block: OnceLock::from(tool_block),
            cancel: CancellationToken::new(),
            token_ratio: 1.0,
            ccr,
            compress_cfg: CompressConfig::default(),
            compression_cache: HashMap::new(),
            tokens_saved: 0,
            compactions: 0,
            refused_prompt_tokens: None,
            prefire: None,
            last_model_call: None,
            cache_state: Default::default(),
            interjections: crate::Interjections::with_notifier(steer),
            rules: crate::rules::RuleSet::default(),
            rule_history,
        };
        // This is the constructor every real resume flow (host, CLI) goes
        // through — the read-before-edit guard must be re-taught here, not
        // only in `load_session`, or a cold resume rejects edits to files the
        // transcript already read.
        agent.rehydrate_file_state();
        agent.settle_unanswered_tool_calls()?;
        agent.restore_cache_clock()?;
        Ok(agent)
    }

    fn reset_request_state(&mut self) {
        self.cache_state = Default::default();
        self.last_model_call = None;
        self.prev_request_hashes.clear();
        self.prev_tools_hash = None;
        self.token_ratio = 1.0;
        self.refused_prompt_tokens = None;
    }

    fn restore_cache_clock(&mut self) -> Result<(), AgentError> {
        self.reset_request_state();
        self.last_model_call = self
            .store
            .last_turn_age(self.session_id())?
            .and_then(|age| std::time::Instant::now().checked_sub(age));
        Ok(())
    }

    /// A transcript that ends on tool calls the model never heard back from
    /// (the app closed, or the turn was stopped, while a tool ran — an
    /// `ask_user_question` parked on the user, say) can't be continued as
    /// is: the provider rejects a `tool_use` with no `tool_result`. Give
    /// each such call a result that says what happened, persisted like any
    /// other, so the next turn goes through and the model knows the call
    /// did nothing rather than assuming it succeeded.
    fn settle_unanswered_tool_calls(&mut self) -> Result<(), AgentError> {
        let Some(missing) = unanswered_tool_call_ids(&self.messages) else {
            return Ok(());
        };
        for id in missing {
            self.push_synthetic(ChatMessage::tool_result(
                id,
                "This tool call was interrupted before it produced a result (the turn \
                 was stopped or the app closed while it ran), so it did nothing. Ask \
                 again or re-run it if it is still needed.",
            ))?;
        }
        Ok(())
    }

    /// Drop (and stop) any in-flight speculative compaction summary — it was
    /// computed against a transcript that is no longer current. Its request
    /// already hit the provider, so the estimated input spend is recorded
    /// (over-counting an early abort beats silently under-counting).
    pub(crate) fn invalidate_prefire(&mut self) {
        if let Some(pre) = self.prefire.take() {
            pre.handle.abort();
            self.record_usage_event(
                self.summary_model(),
                pre.prompt_estimate,
                0,
                "summary",
                &CallOutcome::default(),
            );
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Start a fresh session on this live agent, reusing its client, tools, and
    /// config. Creates a new session row, re-seeds the system prompt, and clears
    /// the in-memory transcript so the next turn begins a new conversation.
    pub fn start_new_session(&mut self, meta: &SessionMeta) -> Result<(), AgentError> {
        let session_id = self.store.create_session(meta)?;
        let mut messages = Vec::new();
        if let Some(prompt) = &self.config.system_prompt {
            let system = ChatMessage::system(prompt.clone());
            self.store.append_message(&session_id, &system)?;
            messages.push(system);
        }
        self.lane_profile = crate::lane_profile::LaneProfile::Full;
        self.tools = self.lane_profile.filter(self.base_tools.clone());
        self.invalidate_tool_cache();
        self.session_id = session_id;
        self.messages = messages;
        self.working_memory = Default::default();
        self.last_persisted_seq = self.messages.len() as i64 - 1;
        self.tokens_used = 0;
        self.prompt_tokens_used = 0;
        self.completion_tokens_used = 0;
        self.cached_prompt_tokens_used = 0;
        self.cache_write_tokens_used = 0;
        self.reset_request_state();
        self.tokens_saved = 0;
        self.compactions = 0;
        self.rule_history = crate::rules::RuleHistory::default();
        self.invalidate_prefire();
        Ok(())
    }

    /// Switch this live agent to an existing session, loading its persisted
    /// transcript into memory. Reuses the current client, tools, and config so
    /// subsequent turns continue the loaded conversation.
    pub fn load_session(&mut self, session_id: String) -> Result<(), AgentError> {
        let (through_seq, mut messages) = self
            .store
            .context_snapshot::<Vec<ChatMessage>>(&session_id)?
            .unwrap_or((-1, Vec::new()));
        let later = self
            .store
            .messages_typed_after::<ChatMessage>(&session_id, through_seq)?;
        self.last_persisted_seq = through_seq + later.len() as i64;
        messages.extend(later);
        let rule_history = self
            .store
            .session_state(&session_id, RULE_HISTORY_STATE)?
            .unwrap_or_default();
        self.lane_profile = crate::lane_profile::LaneProfile::load(&self.store, &session_id)?;
        self.tools = self.lane_profile.filter(self.base_tools.clone());
        self.invalidate_tool_cache();
        self.session_id = session_id;
        self.messages = messages;
        self.working_memory = Default::default();
        self.rule_history = rule_history;
        // Seed the cumulative count from the loaded transcript so a resumed
        // session's dashboard reflects prior usage instead of starting at 0.
        self.restore_cache_clock()?;
        self.tokens_used = self.context_tokens();
        self.rehydrate_file_state();
        self.invalidate_prefire();
        Ok(())
    }

    /// Restore only evidence still present in the working transcript. A
    /// partial read, outline, or patch is never proof of a whole file.
    fn rehydrate_file_state(&self) {
        use harness_tools::{READ_FILE_TOOL, WRITE_FILE_TOOL};
        let (Some(files), Some(workspace)) = (self.tools.files(), self.tools.workspace()) else {
            return;
        };
        #[derive(Default)]
        struct Evidence<'a> {
            reads: Vec<&'a str>,
            written: Option<String>,
            last: usize,
        }
        let mut touched = HashMap::new();
        for (i, call, text) in crate::compact::paired_tool_results(&self.messages) {
            if !matches!(call.name.as_str(), READ_FILE_TOOL | WRITE_FILE_TOOL)
                || text.starts_with("tool error:")
            {
                continue;
            }
            let Ok(mut args) = call.parsed_arguments() else {
                continue;
            };
            if repair::normalize_aliases(&call.name, &mut args).is_err() {
                continue;
            }
            let Some(path) = args.get("path").and_then(|p| p.as_str()) else {
                continue;
            };
            let Ok(abs) = workspace.resolve(path) else {
                continue;
            };
            let entry = touched.entry(abs).or_insert_with(Evidence::default);
            entry.last = i;
            if call.name == READ_FILE_TOOL {
                entry.reads.push(text);
            } else if text.starts_with("wrote ") {
                entry.written = args
                    .get("contents")
                    .and_then(|c| c.as_str())
                    .map(str::to_owned);
            }
        }

        // One disk read per path, in touch order for FileState's bounded history.
        let mut touched: Vec<_> = touched.into_iter().collect();
        touched.sort_unstable_by_key(|(_, e)| e.last);
        for (path, evidence) in touched {
            // A deleted or unreadable file stays untrusted until a fresh read.
            let Ok(current) = std::fs::read_to_string(&path) else {
                continue;
            };
            if evidence.written.as_deref() == Some(&current) {
                files.record(&path, &current);
            } else {
                files.restore_reads(&path, &current, &evidence.reads);
            }
        }
    }

    /// The model the agent currently calls.
    pub fn model(&self) -> &str {
        &self.config.model
    }

    /// The inference client currently in use.
    pub fn client(&self) -> &OxenClient {
        &self.client
    }

    /// The API base URL of the client currently in use — tracks
    /// [`Self::set_client`] swaps, so hosts can show where requests actually go.
    pub fn base_url(&self) -> &str {
        self.client.base_url()
    }

    /// Switch the model used for subsequent turns.
    pub fn set_model(&mut self, model: impl Into<String>) {
        let model = model.into();
        if self.config.model != model {
            self.reset_request_state();
        }
        self.config.model = model;
    }

    /// Swap the underlying inference client (e.g. to move a live conversation
    /// from a local `llama-server` to the cloud endpoint, or vice-versa) without
    /// disturbing the transcript or session. Pair with [`Self::set_model`] so the
    /// request's model matches the new endpoint.
    pub fn set_client(&mut self, client: OxenClient) {
        if self.client.base_url() != client.base_url() {
            self.reset_request_state();
        }
        self.client = client;
    }

    /// Override (or clear, with `None`) the context window used for budgeting —
    /// e.g. after swapping a local model's small window for a cloud model's,
    /// where `None` lets it derive from the model name again.
    pub fn set_context_window(&mut self, window: Option<usize>) {
        self.config.context_window = window;
    }

    /// Set (or clear) the model's reported maximum reply size, after a live
    /// model swap — pairs with [`Agent::set_model`] the way
    /// [`Agent::set_context_window`] does. `None` means unknown: requests fall
    /// back to the configured response reserve.
    pub fn set_max_output_tokens(&mut self, max: Option<usize>) {
        self.config.max_output_tokens = max;
    }

    /// Set (or clear) whether the model accepts image input, after a live
    /// model swap — pairs with [`Agent::set_model`] like the other limit
    /// setters. `Some(false)` keeps pictures out of every request from now
    /// on (see `Agent::outbound_messages`); the transcript itself keeps
    /// them, so switching back to a multimodal model restores its sight.
    pub fn set_accepts_images(&mut self, accepts: Option<bool>) {
        self.config.accepts_images = accepts;
    }

    /// Move the session onto a combo stage: later calls think at the
    /// stage's effort, run on its tier, and are ledgered under `combo` and
    /// the stage. The model itself is the host's to swap first
    /// ([`Self::set_client`], [`Self::set_model`] and the limit setters),
    /// since only the host knows where a model is served.
    pub fn enter_stage(&mut self, combo: &str, stage: &StageModel) {
        let own = self
            .base_effort
            .get_or_insert_with(|| self.config.reasoning_effort.clone())
            .clone();
        // A stage that names no effort thinks as the session would.
        self.config.reasoning_effort = stage.effort.clone().or(own);
        self.set_service_tier(stage.tier.clone());
        self.config.usage_tags = UsageTags {
            combo: combo.to_owned(),
            stage: stage.stage.clone(),
        };
    }

    /// Leave any combo: later calls are ledgered under no stage, think at
    /// the session's own effort again, and run on the model's default tier.
    pub fn leave_combo(&mut self) {
        if let Some(own) = self.base_effort.take() {
            self.config.reasoning_effort = own;
        }
        self.set_service_tier(None);
        self.config.usage_tags = UsageTags::default();
    }

    /// Whether the most recent turn was cut short: stopped by the user (its
    /// cancel token fired) or by a budget or loop guard. Nothing should
    /// follow such a turn automatically.
    pub fn last_turn_cut_short(&self) -> bool {
        self.cancel.is_cancelled() || self.stop.is_some()
    }

    /// The combo and stage this agent's calls are ledgered under.
    pub fn usage_tags(&self) -> &UsageTags {
        &self.config.usage_tags
    }

    /// Route the utility roles (subagent lanes, summaries) for later calls.
    pub fn set_roles(&mut self, roles: ModelRoles) {
        self.config.roles = roles;
    }

    /// The service tier calls to the session model run on, if any.
    pub fn service_tier(&self) -> Option<&str> {
        self.config.service_tier.as_deref()
    }

    /// Run later calls to the session model on `tier` (e.g. `"ultrafast"`),
    /// or on the provider's default with `None`. A model swap does not carry
    /// it over by itself — hosts clear or re-apply it alongside
    /// [`Self::set_model`].
    pub fn set_service_tier(&mut self, tier: Option<String>) {
        self.config.service_tier = tier.filter(|t| !t.is_empty());
    }

    /// Install the stop signal for the next turn. The host keeps a clone so it
    /// can cancel a running turn (`token.cancel()`) without taking the agent's
    /// lock — set a fresh token before each turn so a prior cancellation doesn't
    /// carry over.
    pub fn set_cancel_token(&mut self, token: CancellationToken) {
        self.cancel = token;
    }

    /// A handle for delivering user messages into a *running* turn (mid-turn
    /// steering). Clone it before the turn takes the agent — like the cancel
    /// token — then [`push`](crate::Interjections::push) from anywhere; the
    /// turn loop drains at its safe points. Whatever is still pending when
    /// the turn ends is the host's to recover (usually into its prompt
    /// queue), via [`take_all`](crate::Interjections::take_all).
    pub fn interjections(&self) -> crate::Interjections {
        self.interjections.clone()
    }

    /// Install the stream rules for this session. Hosts discover them a layer
    /// up (in `harness-runtime`, which depends on this crate) and set them
    /// after construction, the same way path-scoped conventions reach the fs
    /// tools.
    pub fn set_rules(&mut self, rules: crate::rules::RuleSet) {
        self.rules = rules;
    }

    /// How many stream rules are watching this session.
    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }

    /// Persist the repeat-policy counters that affect future rule eligibility.
    /// Detached agents have no durable session and intentionally skip this.
    fn save_rule_history(&self) -> Result<(), AgentError> {
        if self.persist_transcript {
            self.store.save_session_state(
                &self.session_id,
                RULE_HISTORY_STATE,
                &self.rule_history,
            )?;
        }
        Ok(())
    }

    /// The effective context window (tokens): the configured override, else a
    /// best-effort size derived from the model name.
    pub fn context_window(&self) -> usize {
        self.config
            .context_window
            .unwrap_or_else(|| budget::context_window_for(&self.config.model))
    }

    /// Estimated tokens the current transcript (+ tool definitions) occupies —
    /// i.e. how full the context window is right now, calibrated by the latest
    /// real usage so the meter and budget reflect actual consumption.
    pub fn context_tokens(&self) -> usize {
        self.calibrated(self.raw_context_tokens())
    }

    fn raw_context_tokens(&self) -> usize {
        let raw = budget::estimate_prompt_tokens_with_tool_chars(
            &self.messages,
            self.tool_block().chars
                + self.working_memory.bytes()
                + self.carried_reasoning_chars(&self.messages),
        );
        // Optional compression can remove the earlier copy. As for other
        // compressed output, budget conservatively until we have usage.
        if self.config.compression == harness_compress::CompressionMode::On {
            return raw;
        }
        let saved = crate::compact::repeated_reads(&self.messages)
            .map(|(i, text)| {
                self.messages[i]
                    .content
                    .as_ref()
                    .map_or(0, |c| c.budget_len().saturating_sub(text.len()))
            })
            .sum();
        raw.saturating_sub(budget::estimate_tokens_for_chars(saved))
    }

    /// The characters of kept reasoning that go back to this model with
    /// `messages`. Counting what another model wrote, which isn't sent, would
    /// compact a chat that fits.
    fn carried_reasoning_chars(&self, messages: &[ChatMessage]) -> usize {
        messages
            .iter()
            .filter_map(|m| m.reasoning_for(&self.config.model))
            .map(|r| r.text.len())
            .sum()
    }

    fn tool_block(&self) -> &ToolBlock {
        self.tool_block.get_or_init(|| ToolBlock::new(&self.tools))
    }

    pub(super) fn invalidate_tool_cache(&mut self) {
        self.tool_block = OnceLock::new();
    }

    /// Scale a raw client-side token estimate by the learned calibration factor.
    fn calibrated(&self, raw: usize) -> usize {
        (raw as f64 * self.token_ratio).round() as usize
    }

    /// Whether the current transcript (+ tools) is within `budget`, calibrated.
    fn fits_budget(&self, budget: usize) -> bool {
        self.context_tokens() <= budget
    }

    /// How fast the last timed model call generated: its final speed
    /// reading. Calls too short to time leave it alone.
    pub fn last_throughput(&self) -> Option<&crate::throughput::Throughput> {
        self.last_throughput.as_ref()
    }

    /// Cumulative estimated tokens sent + generated this run.
    pub fn tokens_used(&self) -> usize {
        self.tokens_used
    }

    /// Cumulative prompt (input) tokens observed this run, for cost pricing.
    pub fn prompt_tokens_used(&self) -> usize {
        self.prompt_tokens_used
    }

    /// Cumulative completion (output) tokens observed this run, for cost pricing.
    pub fn completion_tokens_used(&self) -> usize {
        self.completion_tokens_used
    }

    /// Cumulative prompt tokens the provider served from its prompt cache this
    /// run — the discounted subset of [`Agent::prompt_tokens_used`]. Stays 0
    /// when the endpoint reports no cache activity.
    pub fn cached_prompt_tokens_used(&self) -> usize {
        self.cached_prompt_tokens_used
    }

    /// Cumulative prompt tokens written into the provider's cache this run
    /// (billed at the cache-write premium), when reported.
    pub fn cache_write_tokens_used(&self) -> usize {
        self.cache_write_tokens_used
    }

    /// Route aggregate usage to `store` without changing where this agent's
    /// transcript lives. Used by detached review/fleet agents.
    pub(crate) fn set_usage_store(&mut self, store: Arc<HistoryStore>) {
        self.usage_store = store;
    }

    /// Attribute this agent's spend to `session` in the usage ledger — a
    /// detached lane's tokens belong to the session that spawned it (its own
    /// in-memory session id never reaches the store, so it would otherwise
    /// be attributed to nothing).
    pub(crate) fn set_usage_session(&mut self, session: String) {
        self.usage_session = Some(session);
    }

    /// The session id usage rows are attributed to: the spawning session's
    /// for a detached agent, this agent's own when its transcript persists,
    /// and empty when neither applies (the rows are then attributed to no
    /// session — a host must not read that empty id back as one).
    pub fn usage_session(&self) -> &str {
        match &self.usage_session {
            Some(session) => session.as_str(),
            None if self.persist_transcript => self.session_id.as_str(),
            None => "",
        }
    }

    /// The store usage rows are written to (see [`Agent::usage_session`]):
    /// where a host reads a session tree's spend back from.
    pub fn usage_store(&self) -> &Arc<HistoryStore> {
        &self.usage_store
    }

    /// The configuration this agent runs under.
    pub fn config(&self) -> &AgentConfig {
        &self.config
    }

    /// How many model calls the most recent turn made — a lane's "effort",
    /// reported beside its spend.
    pub fn rounds_last_turn(&self) -> u32 {
        self.rounds_last_turn
    }

    /// Whether the most recent turn was cut short by a spent token budget
    /// (the session's or the tree's). A round cap is reported separately
    /// through [`Agent::turn_stop`].
    pub fn stopped_by_budget(&self) -> bool {
        matches!(
            self.stop,
            Some(TurnStop::SessionBudget | TurnStop::TreeBudget)
        )
    }

    /// What ended the most recent turn early, if anything.
    pub fn turn_stop(&self) -> Option<TurnStop> {
        self.stop
    }

    /// True when the provider cut off the final prose at its output limit.
    pub fn reply_truncated(&self) -> bool {
        self.reply_truncated
    }

    /// Share the session's fork slot (from its `FleetSpawner`) so lanes
    /// spawned with `fork: true` start from this conversation.
    pub fn set_fork_slot(&mut self, slot: crate::fleet_tool::ForkSlot) {
        self.fork_slot = Some(slot);
    }

    /// Publish the transcript for a fork if a spawn is about to run. One
    /// clone per fleet call, never per tool wave.
    pub(crate) fn publish_fork_source(&self, calls: &[harness_llm::types::ToolCall]) {
        let Some(slot) = &self.fork_slot else {
            return;
        };
        if !calls.iter().any(|call| {
            call.function.name == crate::fleet_tool::FLEET_TOOL
                && call.function.arguments.contains("\"fork\"")
        }) {
            return;
        }
        *slot.lock().expect("fork slot poisoned") = Some(Arc::new(self.messages.clone()));
    }

    pub(crate) fn disable_transcript_persistence(&mut self) {
        self.persist_transcript = false;
    }

    /// The tool definitions (JSON schemas) advertised to the model on every
    /// call this turn — i.e. the tools the agent currently has available.
    pub fn tool_definitions(&self) -> Vec<serde_json::Value> {
        self.tool_block().definitions.clone()
    }

    /// The session's permission gate, if one is configured — for the host's
    /// `/permissions` command (live mode switches, rule display).
    pub fn permission_gate(&self) -> Option<&Arc<harness_permissions::PermissionGate>> {
        self.config.permissions.as_ref()
    }

    /// A lane's model call waits for one of the tree's parallel slots (see
    /// `TreeLimits::max_parallel`): however many fleets are running, at
    /// whatever depth, at most that many lane calls are in flight — which
    /// is what a provider's rate limit counts. Every path that reaches the
    /// model takes it here: the turn loop, a compaction summary, a one-shot
    /// completion. The root's own calls need no slot. `None` for the root,
    /// or when `cancel` fired while waiting (the call then sees the token).
    pub(crate) async fn tree_call_slot(
        &self,
        cancel: &CancellationToken,
    ) -> Result<Option<tokio::sync::OwnedSemaphorePermit>, AgentError> {
        if self.config.depth == 0 {
            return Ok(None);
        }
        let Some(tree) = &self.config.tree else {
            return Ok(None);
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Ok(None),
            slot = tree.call_slot() => slot
                .map(Some)
                .map_err(|e| AgentError::Io(std::io::Error::other(e))),
        }
    }

    /// A tool-less agent for one-shot side work that runs *beside* a
    /// session rather than inside it: its transcript lives in memory and is
    /// never persisted, but every call is billed to `usage_session` in
    /// `usage_store` under the caller's call kind (see [`Agent::complete_as`]).
    /// Unlike [`Agent::side_agent`] it needs no live session agent, so a
    /// host can run it while that session's turn holds the agent lock.
    pub fn detached(
        client: OxenClient,
        config: AgentConfig,
        usage_store: Arc<HistoryStore>,
        usage_session: impl Into<String>,
    ) -> Result<Agent, AgentError> {
        let store = Arc::new(HistoryStore::open_in_memory()?);
        let session = store.create_session(&SessionMeta {
            model: config.model.clone(),
            ..Default::default()
        })?;
        let mut agent =
            Agent::new_with(client, ToolRegistry::new(), store, session, config, false)?;
        agent.disable_transcript_persistence();
        agent.set_usage_store(usage_store);
        agent.set_usage_session(usage_session.into());
        Ok(agent)
    }

    /// Record that `model` refused a call's reasoning effort and answered a
    /// resend without it, so the degraded (pricier) call isn't silent.
    pub(crate) fn note_dropped_effort(
        &self,
        assembled: &harness_llm::AssembledMessage,
        model: &str,
        kind: &str,
    ) {
        if assembled.reasoning_effort_dropped {
            crate::errlog::record(
                self.config.error_log.as_deref(),
                "reasoning_effort_dropped",
                serde_json::json!({
                    "session": self.session_id(),
                    "model": model,
                    "kind": kind,
                }),
            );
        }
    }

    /// Run a one-shot completion that is *not* part of the session transcript
    /// (no tools, nothing persisted). Used for side tasks like generating a
    /// theme from a natural-language description, reusing the session's model
    /// and endpoint.
    pub async fn complete(&self, system: &str, user: &str) -> Result<String, AgentError> {
        self.one_shot(system, user, "oneshot", None)
            .await
            .map(|(text, _)| text)
    }

    /// [`Agent::complete`] with the usage ledger's call `kind` chosen by the
    /// caller, so a feature's spend (the study game's question writing, say)
    /// can be told apart from other one-shot work in the same session. Also
    /// returns the tokens (prompt + completion) the call cost.
    ///
    /// Unlike `complete`, the request carries an explicit reply ceiling (the
    /// config's response reserve): a structured reply cut off at a provider's
    /// small default is worse than useless to the caller parsing it.
    pub async fn complete_as(
        &self,
        system: &str,
        user: &str,
        kind: &str,
    ) -> Result<(String, usize), AgentError> {
        self.one_shot(
            system,
            user,
            kind,
            Some(self.config.effective_response_reserve()),
        )
        .await
    }

    async fn one_shot(
        &self,
        system: &str,
        user: &str,
        kind: &str,
        max_tokens: Option<usize>,
    ) -> Result<(String, usize), AgentError> {
        self.one_shot_with_model(&self.config.model, system, user, kind, max_tokens)
            .await
    }

    async fn one_shot_with_model(
        &self,
        model: &str,
        system: &str,
        user: &str,
        kind: &str,
        max_tokens: Option<usize>,
    ) -> Result<(String, usize), AgentError> {
        let messages = vec![
            ChatMessage::system(system.to_string()),
            ChatMessage::user(user.to_string()),
        ];
        // The chat's tier is priced for the chat's model; a side task on
        // another model runs on that model's default tier.
        let tier = (model == self.config.model)
            .then(|| self.config.service_tier.clone())
            .flatten();
        let mut request = ChatRequest::new(model, messages)
            .streaming(true)
            .with_service_tier(tier)
            .with_reasoning_effort(self.config.efforts.side.clone());
        if let Some(max_tokens) = max_tokens {
            request = request.max_tokens(max_tokens);
        }
        // A one-shot side task, not the cancellable turn loop: run it to completion.
        let _slot = self.tree_call_slot(&CancellationToken::new()).await?;
        let started = std::time::Instant::now();
        let client = self
            .config
            .client_for(model, &self.config.model, &self.client)?;
        let assembled = client
            .stream_chat(&request, &CancellationToken::new(), |_| {})
            .await?;
        self.note_dropped_effort(&assembled, &request.model, kind);
        let raw_prompt = budget::estimate_prompt_tokens(&request.messages, &[]);
        let (prompt, completion) = budget::split_oneshot_usage(&assembled, raw_prompt);
        let outcome = CallOutcome {
            model: Some(request.model.clone()),
            service_tier: harness_core::billed_tier(
                request.service_tier.as_deref(),
                assembled.service_tier.as_deref(),
            ),
            cached_prompt_tokens: assembled
                .usage
                .map(|u| u.cached_prompt_tokens() as usize)
                .unwrap_or(0),
            cache_write_tokens: assembled
                .usage
                .map(|u| u.cache_write_tokens() as usize)
                .unwrap_or(0),
            latency_ms: Some(started.elapsed().as_millis() as u64),
            ..CallOutcome::default()
        };
        self.record_usage_event(
            &outcome.billing_key(&request.model),
            prompt,
            completion,
            kind,
            &outcome,
        );
        Ok((assembled.content, prompt.saturating_add(completion)))
    }

    /// Spin up a detached agent for an isolated side task (e.g. one step of a
    /// code-review pipeline): same client, tools, and config as this agent, but
    /// routed through the optional `smol` role and backed by an in-memory store,
    /// so nothing it does touches the user's session, history, or context
    /// window. Its tool set is narrowed by `subagent_tools` (no recursion, no
    /// interactive tools).
    pub fn side_agent(&self) -> Result<Agent, AgentError> {
        self.side_agent_with(self.config.for_subagent())
    }

    /// [`Self::side_agent`] for one stage of a combo: the detached agent
    /// runs on the stage's model (through that model's own endpoint), effort
    /// and tier, and its spend is ledgered under the stage.
    pub fn side_agent_for(&self, stage: &StageModel) -> Result<Agent, AgentError> {
        self.side_agent_with(self.config.for_stage(stage))
    }

    fn side_agent_with(&self, config: AgentConfig) -> Result<Agent, AgentError> {
        let store = Arc::new(HistoryStore::open_in_memory()?);
        let session = store.create_session(&SessionMeta {
            model: config.model.clone(),
            ..Default::default()
        })?;
        let client = self
            .config
            .client_for(&config.model, &self.config.model, &self.client)?;
        let mut side = Agent::new(
            client,
            subagent_tools(self.tools.clone()),
            store,
            session,
            config,
        )?;
        side.disable_transcript_persistence();
        side.set_usage_store(self.usage_store.clone());
        // Its spend is this session's spend: a review or fleet the user ran
        // from here shows up in this thread's cost, not in a phantom bucket.
        side.set_usage_session(self.usage_session().to_owned());
        Ok(side)
    }

    /// Persist one model call with full attribution: which model actually ran
    /// (compaction may route to a cheaper summarizer), what kind of call it
    /// was, the cache-read/cache-write split, latency, and retries burned.
    fn record_usage_event(
        &self,
        model: &str,
        prompt_tokens: usize,
        completion_tokens: usize,
        kind: &str,
        outcome: &CallOutcome,
    ) {
        let request_id = if outcome.request_id.is_empty() {
            new_request_id()
        } else {
            outcome.request_id.clone()
        };
        let written = self.usage_store.record_model_usage_detailed(
            model,
            self.usage_source(),
            prompt_tokens,
            completion_tokens,
            &harness_store::UsageDetail {
                session_id: self.usage_session(),
                kind,
                cached_prompt_tokens: outcome.cached_prompt_tokens,
                cache_write_tokens: outcome.cache_write_tokens,
                latency_ms: outcome.latency_ms,
                retries: outcome.retries,
                combo: &self.config.usage_tags.combo,
                stage: &self.config.usage_tags.stage,
                requested_model: outcome
                    .requested_model
                    .as_deref()
                    .unwrap_or_else(|| model.split('@').next().unwrap_or(model)),
                request_id: &request_id,
                turn_seq: self.turn_seq,
                rate: self.config.price_book.as_ref().and_then(|b| b.rate(model)),
            },
        );
        if let Err(error) = written {
            self.report_lost_usage(model, prompt_tokens, completion_tokens, kind, &error);
        }
        let total = prompt_tokens.saturating_add(completion_tokens);
        if total > 0 {
            let _ = self
                .usage_store
                .meta_add_i64("total_tokens_used", total as i64);
        }
        // A lane's call comes out of the tree's shared wallet at what it
        // bills for (see [`budget::billable_tokens`]); the root's own calls
        // are the session budget's business.
        if self.config.depth > 0 {
            if let Some(tree) = &self.config.tree {
                let billable = budget::billable_tokens(
                    prompt_tokens,
                    completion_tokens,
                    outcome.cached_prompt_tokens,
                    outcome.cache_write_tokens,
                );
                tree.charge_tokens(self.session_id(), billable as u64);
            }
        }
    }

    /// A usage row that could not be written is spend the meter will never
    /// show. Say so where every reader of the ledger sees it (their totals
    /// become floors) and leave the lost row in the developer log, where it
    /// can be added back by hand.
    fn report_lost_usage(
        &self,
        model: &str,
        prompt_tokens: usize,
        completion_tokens: usize,
        kind: &str,
        error: &harness_store::HistoryError,
    ) {
        self.usage_store.note_usage_write_failure();
        tracing::warn!("usage ledger write failed for {model}: {error}");
        crate::errlog::record(
            self.config.error_log.as_deref(),
            "usage_ledger_write_failed",
            serde_json::json!({
                "session": self.usage_session(),
                "model": model,
                "kind": kind,
                "combo": self.config.usage_tags.combo,
                "stage": self.config.usage_tags.stage,
                "prompt_tokens": prompt_tokens,
                "completion_tokens": completion_tokens,
                "error": error.to_string(),
            }),
        );
    }

    /// The model compaction summaries run on: the configured cheap summarizer
    /// when set, else the session model.
    pub(crate) fn summary_model(&self) -> &str {
        self.config
            .roles
            .resolve(crate::config::Role::Summary, &self.config.model)
    }

    /// Only the public Oxen hub catalog has rates this harness can apply. Local
    /// llama-server and custom/self-hosted endpoints remain explicitly
    /// unpriced instead of being mislabeled as free cloud usage.
    fn usage_source(&self) -> &'static str {
        if harness_llm::host_from_base_url(self.client.base_url()) == "hub.oxen.ai" {
            "oxen_cloud"
        } else {
            "unpriced"
        }
    }

    /// Record a synthetic, already-settled user/assistant exchange in the
    /// session without calling the model — how a side task's result (e.g. a
    /// code-review report) enters the conversation so follow-up turns can refer
    /// to it. Both messages persist to the store like any turn's would.
    pub fn inject_exchange(
        &mut self,
        user: impl Into<String>,
        assistant: impl Into<String>,
    ) -> Result<(), AgentError> {
        self.push(ChatMessage::user(user.into()))?;
        self.push(ChatMessage::assistant(assistant.into()))
    }

    /// The current in-memory transcript.
    pub fn messages(&self) -> &[ChatMessage] {
        &self.messages
    }

    /// Persist a message to the session, then append it to the in-memory
    /// transcript — the order every message takes into history.
    pub(crate) fn push(&mut self, message: ChatMessage) -> Result<(), AgentError> {
        self.push_with(message, StoredAs::Normal)
    }

    /// Append a message the harness composed rather than the user typed (a
    /// delivered background result, a fleet's aside, the image stub after a
    /// tool result). The model sees it like any other message; the store
    /// flags it so a rewind never offers it as one of "your" messages.
    fn push_synthetic(&mut self, message: ChatMessage) -> Result<(), AgentError> {
        self.push_with(message, StoredAs::Synthetic)
    }

    /// The address of the turn now running: the `seq` of the last message
    /// persisted when the turn started, which is the user message that
    /// started it (a fresh turn pushes it first; a retried turn re-drives a
    /// transcript that ends on it). `None` when the transcript isn't
    /// persisted, so there is no seq to come back to.
    fn current_turn_seq(&self) -> Option<i64> {
        (self.persist_transcript && self.last_persisted_seq >= 0).then_some(self.last_persisted_seq)
    }

    fn push_with(&mut self, message: ChatMessage, kind: StoredAs) -> Result<(), AgentError> {
        if self.persist_transcript {
            // Replay needs a typed failure bit. Keep it out of ChatMessage so it
            // can never be forwarded to a provider or included in model input.
            let raw = if matches!(kind, StoredAs::FailedTool) {
                let mut value = serde_json::to_value(&message)?;
                value["oxen_tool_failed"] = serde_json::Value::Bool(true);
                serde_json::to_string(&value)?
            } else {
                serde_json::to_string(&message)?
            };
            let title: Option<Cow<'_, str>> = if message.role == "user" {
                message.content.as_ref().map(|content| match content {
                    harness_llm::types::MessageContent::Text(text) => Cow::Borrowed(text.as_str()),
                    parts => Cow::Owned(parts.as_text()),
                })
            } else {
                None
            };
            let title = title.map(|text| {
                Cow::Owned(harness_core::text::truncate_with_marker(
                    text.as_ref(),
                    512,
                    "…",
                ))
            });
            self.last_persisted_seq = if matches!(kind, StoredAs::Synthetic) {
                self.store.append_raw_synthetic_message(
                    &self.session_id,
                    &message.role,
                    title.as_deref(),
                    &raw,
                )?
            } else {
                self.store.append_raw_message(
                    &self.session_id,
                    &message.role,
                    title.as_deref(),
                    &raw,
                )?
            };
        }
        self.messages.push(message);
        Ok(())
    }

    /// Merge durable project media into the first real user turn. A resumed
    /// chat that already has a user message never reattaches it, and detached
    /// side agents clear this list when they are built.
    fn attachments_for_turn(
        &self,
        mut attachments: Vec<Attachment>,
    ) -> Result<Vec<Attachment>, AgentError> {
        if self.messages.iter().any(|message| message.role == "user") {
            return Ok(attachments);
        }
        for path in &self.config.initial_attachments {
            attachments.push(Attachment::from_path(path)?);
        }
        Ok(attachments)
    }

    /// Persist the compact working set separately from verbatim history.
    fn save_context_snapshot(&self) {
        if self.persist_transcript {
            let _ = self.store.save_context_snapshot(
                &self.session_id,
                self.last_persisted_seq,
                &self.messages,
            );
        }
    }

    /// Follow an image-bearing tool result with the images themselves, as a
    /// multimodal user message (the `tool` role is text-only on the wire; see
    /// [`harness_core::attach`]). Only files that classify as images are
    /// attached — the marker mechanism must never become a way to inline
    /// arbitrary local files (keys, configs) into the transcript. Best-effort:
    /// a failure pushes a short note instead, so the model isn't left hunting
    /// for an image the result text promised.
    pub(crate) fn push_tool_images(&mut self, paths: &[String]) -> Result<(), AgentError> {
        use harness_llm::AttachmentKind;

        let mut images = Vec::new();
        for path in paths {
            match Attachment::from_path(path) {
                Ok(att) if att.kind == AttachmentKind::Image => images.push(att),
                Ok(att) => {
                    tracing::warn!("refusing non-image tool attachment {path} ({:?})", att.kind)
                }
                Err(e) => tracing::warn!("skipping tool image {path}: {e}"),
            }
        }
        let attached = if images.is_empty() {
            None
        } else {
            build_user_message(
                "The image(s) produced by the tool call above:".into(),
                &images,
                self.attachments.as_ref(),
            )
            .map_err(|e| tracing::warn!("could not attach tool images: {e}"))
            .ok()
        };
        match attached {
            Some(message) => self.push_synthetic(message),
            None => self.push_synthetic(ChatMessage::user(
                "(the tool's image could not be attached — verify another way, e.g. logs)"
                    .to_string(),
            )),
        }
    }

    /// The transcript prepared for sending: a clone of the in-memory messages
    /// with any on-disk attachment references hydrated back into inline data
    /// URIs the provider can consume. When no attachment store is configured the
    /// messages already carry inline content, so this is just the clone.
    ///
    /// A model the catalog marks text-only never sees an image part: each is
    /// swapped for a note naming the file, so the request goes through and
    /// the model knows what it's missing. This is the single chokepoint —
    /// user attachments, tool screenshots, generated images, and a transcript
    /// resumed onto a different model all pass here — so the transcript can
    /// keep the images and a later multimodal model can still look at them.
    fn outbound_messages(&self) -> Vec<ChatMessage> {
        let mut messages = self.messages.clone();
        self.working_memory
            .apply(&mut messages, self.last_persisted_seq);
        regroup_tool_results(&mut messages);
        // A tool call the model produced with no arguments, or arguments cut
        // off mid-JSON, is kept verbatim in the transcript but must not be
        // re-sent as-is: providers reject a call whose `arguments` isn't
        // valid JSON with a 400 that ends the turn (and is rightly never
        // retried). Send something valid that still says what happened.
        for message in messages.iter_mut() {
            for call in message.tool_calls.iter_mut().flatten() {
                call.function.arguments = sendable_arguments(&call.function.arguments);
            }
        }
        if self.config.accepts_images == Some(false) {
            for message in messages.iter_mut() {
                if let Some(content) = message.content.as_mut() {
                    strip_image_parts(content, &self.config.model);
                }
            }
        }
        // Old media leave the request in batches rather than one per new
        // attachment, so already-sent messages stay byte-identical and
        // cached between drops (see `settle_media_window`).
        let root = self
            .attachments
            .as_ref()
            .map_or_else(|| std::path::Path::new("."), |store| store.root());
        harness_llm::settle_media_window(&mut messages, root);
        if let Some(store) = &self.attachments {
            let mut remaining_bytes = MAX_OUTBOUND_ATTACHMENT_BYTES;
            let mut remaining_parts = MAX_OUTBOUND_ATTACHMENT_PARTS;
            for message in messages.iter_mut().rev() {
                if let Some(content) = message.content.as_mut() {
                    hydrate_content_bounded(
                        content,
                        store.root(),
                        &mut remaining_bytes,
                        &mut remaining_parts,
                    );
                }
            }
        }
        messages
    }
}

/// Replace every image part in `content` with a text note, for a model that
/// cannot take image input. The note names the stored file (or says the image
/// was inline) so the model can point the user at it or ask for a model swap,
/// rather than being left hunting for a picture the surrounding text promised.
fn strip_image_parts(content: &mut MessageContent, model: &str) {
    let MessageContent::Parts(parts) = content else {
        return;
    };
    for part in parts.iter_mut() {
        if let ContentPart::ImageUrl { image_url } = part {
            let location = if image_url.url.starts_with("data:") {
                "it was attached inline".to_string()
            } else {
                format!("it is saved at {}", image_url.url)
            };
            *part = ContentPart::text(format!(
                "[image omitted: {model} accepts text only, so it was not sent; {location}. \
                 Switch to a model with image input to look at it.]"
            ));
        }
    }
}

/// Build the user message for a turn: a plain-text message when there are no
/// attachments, otherwise a multimodal message with the text followed by each
/// attachment's content part.
///
/// When `store` is `Some`, image/PDF attachments are persisted to disk and the
/// message records a project-relative path; otherwise they're inlined as data
/// URIs (legacy behavior). Returns an error only if writing an attachment fails.
fn build_user_message(
    text: String,
    attachments: &[Attachment],
    store: Option<&AttachmentStore>,
) -> Result<ChatMessage, AgentError> {
    if attachments.is_empty() {
        return Ok(ChatMessage::user(text));
    }
    // Measured the way the outbound budget is: in wire bytes (base64 is 4/3
    // the raw size). Checking raw bytes here would admit an attachment the
    // hydrator then silently drops from the very turn it was attached in.
    let total_bytes = attachments
        .iter()
        .map(|a| base64_len(a.bytes.len()))
        .sum::<usize>();
    if total_bytes > MAX_OUTBOUND_ATTACHMENT_BYTES {
        return Err(AgentError::AttachmentsTooLarge {
            size: total_bytes,
            max: MAX_OUTBOUND_ATTACHMENT_BYTES,
        });
    }
    let mut parts = Vec::with_capacity(attachments.len() + 1);
    if !text.is_empty() {
        parts.push(ContentPart::text(text));
    }
    for att in attachments {
        let part = match store {
            Some(store) => store.store_part(att)?,
            None => att.to_content_part(),
        };
        parts.push(part);
    }
    Ok(ChatMessage::user_parts(parts))
}

/// `arguments` as a provider will accept them: valid JSON, always. Empty
/// becomes `{}`; text that isn't JSON (a reply cut at its output limit)
/// is carried as a string field so the model still sees what it sent.
fn sendable_arguments(arguments: &str) -> String {
    if arguments.trim().is_empty() {
        return "{}".to_string();
    }
    if serde_json::from_str::<serde_json::Value>(arguments).is_ok() {
        return arguments.to_string();
    }
    serde_json::json!({ "unparsed_arguments": arguments }).to_string()
}

/// Move every round's `tool` results directly behind the assistant message
/// that made the calls, ahead of anything that got in between them.
///
/// Providers require a reply's results to follow it with nothing in between.
/// Transcripts written before image follow-ups waited for the whole round
/// hold `result, image, result, image` after a reply with two image-producing
/// calls, and every request on such a chat is a 400. The stored history stays
/// verbatim; only what is sent is put in order. A no-op on a well-formed
/// transcript.
fn regroup_tool_results(messages: &mut [ChatMessage]) {
    let mut start = 0;
    while start < messages.len() {
        let is_round = messages[start].role == "assistant"
            && messages[start]
                .tool_calls
                .as_deref()
                .is_some_and(|calls| !calls.is_empty());
        start += 1;
        if !is_round {
            continue;
        }
        // The round runs to the next assistant message; within it, results
        // go first and everything else keeps its order behind them.
        let len = messages[start..]
            .iter()
            .position(|m| m.role == "assistant")
            .unwrap_or(messages.len() - start);
        let round = &mut messages[start..start + len];
        if let Some(last_result) = round.iter().rposition(|m| m.role == "tool") {
            round[..=last_result].sort_by_key(|m| m.role != "tool");
        }
        start += len;
    }
}

/// The ids of the tool calls in a transcript's trailing assistant round that
/// have no `tool` result yet — `None` when the transcript doesn't end on such
/// a round (it ends on a reply, a user message, or a complete tool round).
fn unanswered_tool_call_ids(messages: &[ChatMessage]) -> Option<Vec<String>> {
    // Walk back over the trailing tool results to the round's assistant call.
    let mut answered = std::collections::HashSet::new();
    let mut i = messages.len();
    while i > 0 && messages[i - 1].role == "tool" {
        if let Some(id) = &messages[i - 1].tool_call_id {
            answered.insert(id.clone());
        }
        i -= 1;
    }
    let round = messages.get(i.checked_sub(1)?)?;
    if round.role != "assistant" {
        return None;
    }
    let missing: Vec<String> = round
        .tool_calls
        .as_deref()?
        .iter()
        .filter(|call| !answered.contains(&call.id))
        .map(|call| call.id.clone())
        .collect();
    (!missing.is_empty()).then_some(missing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_session;

    #[test]
    fn arguments_are_always_sent_as_valid_json() {
        assert_eq!(sendable_arguments(""), "{}");
        assert_eq!(sendable_arguments("  "), "{}");
        assert_eq!(sendable_arguments(r#"{"a":1}"#), r#"{"a":1}"#);
        let healed: serde_json::Value =
            serde_json::from_str(&sendable_arguments(r#"{"path": "a.r"#)).unwrap();
        assert_eq!(healed["unparsed_arguments"], r#"{"path": "a.r"#);
    }

    /// The transcript keeps the empty call the model made; what goes back
    /// to the provider is a call it will accept, so the turn goes on.
    #[tokio::test]
    async fn an_empty_tool_call_in_the_transcript_is_resent_as_empty_json() {
        let mut server = mockito::Server::new_async().await;
        let ok = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::AllOf(vec![mockito::Matcher::Regex(
                r#""name":"canvas","arguments":"\{\}""#.into(),
            )]))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(crate::test_support::sse_prose("carrying on"))
            .expect(1)
            .create_async()
            .await;
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "m");
        for m in [
            serde_json::json!({"role": "user", "content": "write it up"}),
            serde_json::json!({"role": "assistant", "content": null, "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "canvas", "arguments": ""}}]}),
            serde_json::json!({"role": "tool", "tool_call_id": "c1", "content": "tool error: invalid arguments: missing field `format`"}),
        ] {
            store.append_message(&session, &m).unwrap();
        }
        let mut agent = Agent::resume_from_store(
            OxenClient::new(server.url(), "k", "m"),
            harness_tools::ToolRegistry::new(),
            store,
            session,
            AgentConfig {
                system_prompt: None,
                ..AgentConfig::default()
            },
        )
        .unwrap();
        let text = agent.run_turn("go on", |_| {}).await.unwrap();
        ok.assert_async().await;
        assert_eq!(text, "carrying on");
        // The stored transcript is untouched: the call stays as the model made it.
        assert_eq!(
            agent
                .messages()
                .iter()
                .find(|m| m.role == "assistant")
                .unwrap()
                .tool_calls
                .as_ref()
                .unwrap()[0]
                .function
                .arguments,
            ""
        );
    }

    /// The wallet every lane of a turn shares is spent in billable tokens:
    /// a lane whose context is mostly served from the prompt cache pays for
    /// the uncached slice and its reply, not for re-sending what it already
    /// sent. Otherwise a lane reading many pages spends quadratically in
    /// tool rounds while the bill grows linearly.
    #[tokio::test]
    async fn a_lane_charges_the_tree_only_for_uncached_tokens() {
        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(crate::test_support::sse_prose_with_usage(
                "done", 1000, 50, 800,
            ))
            .expect(1)
            .create_async()
            .await;
        let tree = Arc::new(crate::TreeBudget::default());
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "m");
        let mut lane = Agent::new(
            OxenClient::new(server.url(), "k", "m"),
            harness_tools::ToolRegistry::new(),
            store,
            session,
            AgentConfig {
                system_prompt: None,
                depth: 1,
                tree: Some(tree.clone()),
                ..AgentConfig::default()
            },
        )
        .unwrap();
        lane.run_turn("go", |_| {}).await.unwrap();
        assert_eq!(
            tree.usage().tokens,
            250,
            "1000 prompt - 800 cached + 50 reply"
        );
        assert_eq!(tree.usage().requests, 1);
        // The lane's own meter still reports the gross figure the provider
        // processed; that is what a context readout is for.
        assert_eq!(lane.tokens_used(), 1050);
    }

    /// Every path to the model waits for a tree call slot, not just the turn
    /// loop: a one-shot completion from a lane queues like its other calls.
    #[tokio::test]
    async fn a_lanes_one_shot_completion_waits_for_a_call_slot() {
        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(crate::test_support::sse_prose("answer"))
            .expect(1)
            .create_async()
            .await;
        let tree = Arc::new(crate::TreeBudget::new(crate::TreeLimits {
            max_parallel: 1,
            ..Default::default()
        }));
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "m");
        let lane = Agent::new(
            OxenClient::new(server.url(), "k", "m"),
            harness_tools::ToolRegistry::new(),
            store,
            session,
            AgentConfig {
                system_prompt: None,
                depth: 1,
                tree: Some(tree.clone()),
                ..AgentConfig::default()
            },
        )
        .unwrap();
        let held = tree.call_slot().await.unwrap();
        let blocked = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            lane.complete("s", "u"),
        )
        .await;
        assert!(blocked.is_err(), "no call while the one slot is held");
        drop(held);
        assert_eq!(lane.complete("s", "u").await.unwrap(), "answer");
        assert_eq!(tree.free_slots(), 1);
    }

    /// A detached agent runs beside a session: its one-shot is billed to the
    /// session it names (in the store it was handed), and reports its cost.
    #[tokio::test]
    async fn a_detached_one_shot_bills_the_named_session() {
        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(crate::test_support::sse_prose("answer"))
            .create_async()
            .await;
        let ledger = Arc::new(HistoryStore::open_in_memory().unwrap());
        let owner = test_session(&ledger, "m");
        let side = Agent::detached(
            OxenClient::new(server.url(), "k", "cheap"),
            AgentConfig {
                model: "cheap".into(),
                system_prompt: None,
                ..AgentConfig::default()
            },
            ledger.clone(),
            owner.clone(),
        )
        .unwrap();
        assert_eq!(side.usage_session(), owner);
        let (text, tokens) = side.complete_as("s", "u", "study").await.unwrap();
        assert_eq!(text, "answer");
        assert!(tokens > 0);
        let usage = ledger.usage_for_session(&owner).unwrap();
        assert_eq!(
            (usage.prompt_tokens + usage.completion_tokens) as usize,
            tokens
        );
    }

    /// Side work asks for its role's reasoning effort; the turn loop sends
    /// the session's own, which by default is none at all.
    #[tokio::test]
    async fn one_shots_ask_for_the_side_effort_and_turns_for_their_own() {
        let mut server = mockito::Server::new_async().await;
        let low = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::PartialJson(
                serde_json::json!({"reasoning_effort": "low"}),
            ))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(crate::test_support::sse_prose("side"))
            .expect(1)
            .create_async()
            .await;
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "m");
        let mut agent = Agent::new(
            OxenClient::new(server.url(), "k", "m"),
            ToolRegistry::new(),
            store,
            session,
            AgentConfig {
                model: "m".into(),
                system_prompt: None,
                efforts: crate::RoleEfforts {
                    side: Some("low".into()),
                    ..Default::default()
                },
                ..AgentConfig::default()
            },
        )
        .unwrap();
        assert_eq!(agent.complete("s", "u").await.unwrap(), "side");
        low.assert_async().await;

        server.reset();
        let plain = server
            .mock("POST", "/chat/completions")
            .match_request(|r| {
                !String::from_utf8_lossy(r.body().unwrap_or(&Vec::new()))
                    .contains("reasoning_effort")
            })
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(crate::test_support::sse_prose("turn"))
            .expect(1)
            .create_async()
            .await;
        assert_eq!(agent.run_turn("hi", |_| {}).await.unwrap(), "turn");
        plain.assert_async().await;
    }

    #[test]
    fn repeated_context_checks_and_requests_share_one_schema_build() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct CountSchemas(Arc<AtomicUsize>);
        #[async_trait::async_trait]
        impl harness_tools::Tool for CountSchemas {
            fn name(&self) -> &str {
                "count"
            }
            fn description(&self) -> &str {
                "count schemas"
            }
            fn parameters_schema(&self) -> serde_json::Value {
                self.0.fetch_add(1, Ordering::Relaxed);
                serde_json::json!({"type":"object"})
            }
            async fn invoke(
                &self,
                _: serde_json::Value,
                _: &harness_tools::CallContext,
            ) -> Result<String, harness_tools::ToolError> {
                Ok("ok".into())
            }
        }
        let count = Arc::new(AtomicUsize::new(0));
        let tools = ToolRegistry::new().with(Arc::new(CountSchemas(count.clone())));
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "m");
        let mut agent = Agent::new(
            OxenClient::new("http://localhost", "k", "m"),
            tools,
            store,
            session,
            AgentConfig::default(),
        )
        .unwrap();
        for _ in 0..5 {
            let defs = agent.tool_definitions();
            assert_eq!(defs.len(), 1);
            assert_eq!(
                agent.context_tokens(),
                budget::estimate_prompt_tokens(agent.messages(), &defs)
            );
        }
        assert_eq!(count.load(Ordering::Relaxed), 1);
        agent.make_tool_less("brief");
        assert!(agent.tool_definitions().is_empty());
        assert_eq!(
            agent.context_tokens(),
            budget::estimate_prompt_tokens(agent.messages(), &[])
        );
    }

    #[test]
    fn resume_only_restores_ranges_that_still_match_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = harness_tools::Workspace::new(dir.path()).unwrap();
        let path = workspace.resolve("src.txt").unwrap();
        std::fs::write(&path, "alpha\nunseen\nchanged\ndelta\n").unwrap();
        let tools = ToolRegistry::default_for_workspace(workspace);
        let files = tools.files().unwrap().clone();
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "m");
        let call = serde_json::json!({
            "role":"assistant", "tool_calls":[{"id":"r","type":"function","function":{
                "name":"read_file", "arguments":r#"{"path":"src.txt","ranges":["1","3-4"]}"#
            }}]
        });
        store.append_message(&session, &call).unwrap();
        store
            .append_message(
                &session,
                &ChatMessage::tool_result(
                    "r",
                    "     1\talpha\n     3\told\n     4\tdelta\n… [3 of 4 lines selected]\n",
                ),
            )
            .unwrap();
        let client = OxenClient::new("http://localhost", "key", "m");
        Agent::resume_from_store(client, tools, store, session, AgentConfig::default()).unwrap();
        assert_eq!(files.seen_ranges(&path), [(1, 1), (4, 4)]);
    }

    /// A cold resume must re-teach the read-before-edit guard everything this
    /// transcript already read — the reads are in the resumed model's context,
    /// so refusing an edit "from memory" would be a false accusation. Seen in
    /// the wild: README.md read twice, then write_file refused after a resume.
    #[test]
    fn resume_rehydrates_the_read_before_edit_guard_from_the_transcript() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("seen.txt"), "hello\n").unwrap();
        std::fs::write(dir.path().join("unseen.txt"), "nope\n").unwrap();
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = store
            .create_session(&harness_store::SessionMeta {
                workspace: dir.path().display().to_string(),
                model: "m".into(),
                ..Default::default()
            })
            .unwrap();

        // The transcript: a successful read of seen.txt, and a FAILED edit of
        // unseen.txt (a refusal must not count as having seen the file).
        let call = |id: &str, name: &str, path: &str| {
            serde_json::json!({
                "role": "assistant", "content": null,
                "tool_calls": [{"id": id, "type": "function",
                    "function": {"name": name, "arguments": format!("{{\"path\":\"{path}\"}}")}}]
            })
        };
        store
            .append_message(&session, &call("c1", "read_file", "seen.txt"))
            .unwrap();
        store
            .append_message(
                &session,
                &serde_json::json!({
                    "role": "tool", "tool_call_id": "c1", "content": "     1\thello"
                }),
            )
            .unwrap();
        store
            .append_message(&session, &call("c2", "edit_file", "unseen.txt"))
            .unwrap();
        store
            .append_message(&session, &serde_json::json!({
                "role": "tool", "tool_call_id": "c2",
                "content": "tool error: invalid arguments: `read_file` unseen.txt before editing it"
            }))
            .unwrap();

        let workspace = harness_tools::Workspace::new(dir.path()).unwrap();
        let seen = workspace.resolve("seen.txt").unwrap();
        let unseen = workspace.resolve("unseen.txt").unwrap();

        // Path 1: `resume_from_store` — the constructor every REAL resume
        // flow (host agent_or_build, CLI resume) goes through. The transcript's
        // read survives the resume; the refused file doesn't.
        {
            let registry = ToolRegistry::default_for_workspace(workspace.clone());
            let files = registry.files().unwrap().clone();
            let client = OxenClient::new("http://127.0.0.1:1".to_string(), "k", "m");
            let _agent = Agent::resume_from_store(
                client,
                registry,
                store.clone(),
                session.clone(),
                AgentConfig::default(),
            )
            .unwrap();
            assert!(files.guard("seen.txt", &seen, "hello\n").is_ok());
            assert!(files.guard("unseen.txt", &unseen, "nope\n").is_err());
        }

        // Path 2: `load_session` — a live agent switching to the session.
        {
            let registry = ToolRegistry::default_for_workspace(workspace.clone());
            let files = registry.files().unwrap().clone();
            let client = OxenClient::new("http://127.0.0.1:1".to_string(), "k", "m");
            let mut agent = Agent::new(
                client,
                registry,
                store,
                session.clone(),
                AgentConfig::default(),
            )
            .unwrap();
            agent.load_session(session).unwrap();
            assert!(files.guard("seen.txt", &seen, "hello\n").is_ok());
            assert!(files.guard("unseen.txt", &unseen, "nope\n").is_err());
        }
    }

    #[test]
    fn user_message_is_plain_without_attachments_and_multimodal_with() {
        use harness_llm::types::MessageContent;

        let plain = build_user_message("hi".into(), &[], None).unwrap();
        assert!(matches!(plain.content, Some(MessageContent::Text(_))));

        let img = Attachment::from_bytes("a.png", vec![1, 2, 3]).unwrap();
        let multi = build_user_message("look".into(), std::slice::from_ref(&img), None).unwrap();
        match multi.content {
            Some(MessageContent::Parts(parts)) => assert_eq!(parts.len(), 2), // text + image
            other => panic!("expected multimodal parts, got {other:?}"),
        }
    }

    #[test]
    fn stored_attachment_is_referenced_by_path_then_hydrated_for_sending() {
        use harness_llm::types::{ContentPart, MessageContent};

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = store
            .create_session(&SessionMeta {
                workspace: dir.path().display().to_string(),
                model: "claude-opus-4-8".into(),
                ..Default::default()
            })
            .unwrap();
        let client = OxenClient::new("http://localhost/api/ai", "key", "claude-opus-4-8");
        let config = AgentConfig {
            attachment_root: Some(dir.path().to_path_buf()),
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(client, ToolRegistry::new(), store, session, config).unwrap();

        let img = Attachment::from_bytes("a.png", vec![9, 8, 7]).unwrap();
        let msg = build_user_message(
            "look".into(),
            std::slice::from_ref(&img),
            agent.attachments.as_ref(),
        )
        .unwrap();
        agent.push(msg).unwrap();

        // Persisted/in-memory form references a project-relative path (small).
        let stored = agent.messages().last().unwrap();
        match &stored.content {
            Some(MessageContent::Parts(parts)) => match &parts[1] {
                ContentPart::ImageUrl { image_url } => {
                    assert!(image_url.url.starts_with(".oxen-harness/attachments/"));
                    assert!(!image_url.url.contains("base64"));
                }
                other => panic!("expected image part, got {other:?}"),
            },
            other => panic!("expected parts, got {other:?}"),
        }

        // Outbound form hydrates that reference back to an inline data URI.
        let outbound = agent.outbound_messages();
        match &outbound.last().unwrap().content {
            Some(MessageContent::Parts(parts)) => match &parts[1] {
                ContentPart::ImageUrl { image_url } => {
                    assert!(image_url.url.starts_with("data:image/png;base64,"))
                }
                other => panic!("expected image part, got {other:?}"),
            },
            other => panic!("expected parts, got {other:?}"),
        }
    }

    #[test]
    fn text_only_model_gets_a_note_in_place_of_every_image_part() {
        use harness_llm::types::{ContentPart, MessageContent};

        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "deepseek-v4-pro");
        let client = OxenClient::new("http://localhost/api/ai", "key", "deepseek-v4-pro");
        let config = AgentConfig {
            model: "deepseek-v4-pro".into(),
            attachment_root: Some(dir.path().to_path_buf()),
            accepts_images: Some(false),
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(client, ToolRegistry::new(), store, session, config).unwrap();

        // The generated-image follow-up a tool produces (see push_tool_images).
        let img = Attachment::from_bytes("ox.png", vec![1, 2, 3]).unwrap();
        let msg = build_user_message(
            "The image(s) produced by the tool call above:".into(),
            std::slice::from_ref(&img),
            agent.attachments.as_ref(),
        )
        .unwrap();
        agent.push(msg).unwrap();

        // Outbound: no image part survives; a note names the stored file.
        let outbound = agent.outbound_messages();
        let Some(MessageContent::Parts(parts)) = &outbound.last().unwrap().content else {
            panic!("expected parts");
        };
        assert!(
            !parts
                .iter()
                .any(|p| matches!(p, ContentPart::ImageUrl { .. })),
            "a text-only model must never be sent an image part"
        );
        match &parts[1] {
            ContentPart::Text { text } => {
                assert!(text.contains("image omitted"), "{text}");
                assert!(text.contains("deepseek-v4-pro"), "{text}");
                assert!(text.contains(".oxen-harness/attachments/"), "{text}");
            }
            other => panic!("expected a note, got {other:?}"),
        }

        // The transcript keeps the image: swap to a multimodal model and it
        // rides out hydrated, exactly as before.
        agent.set_accepts_images(Some(true));
        let outbound = agent.outbound_messages();
        let Some(MessageContent::Parts(parts)) = &outbound.last().unwrap().content else {
            panic!("expected parts");
        };
        assert!(
            matches!(&parts[1], ContentPart::ImageUrl { image_url } if image_url.url.starts_with("data:image/png"))
        );

        // Unknown capability (None) also sends the image — only a known "no" strips.
        agent.set_accepts_images(None);
        let outbound = agent.outbound_messages();
        let Some(MessageContent::Parts(parts)) = &outbound.last().unwrap().content else {
            panic!("expected parts");
        };
        assert!(matches!(&parts[1], ContentPart::ImageUrl { .. }));
    }

    #[test]
    fn durable_project_media_is_only_added_to_the_first_user_turn() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("reference.png");
        std::fs::write(&image, [1, 2, 3]).unwrap();
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new("http://localhost/api/ai", "key", "claude-opus-4-8");
        let config = AgentConfig {
            initial_attachments: vec![image],
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(client, ToolRegistry::new(), store, session, config).unwrap();

        assert_eq!(agent.attachments_for_turn(vec![]).unwrap().len(), 1);
        agent.push(ChatMessage::user("first")).unwrap();
        assert!(agent.attachments_for_turn(vec![]).unwrap().is_empty());
    }

    #[test]
    fn side_agent_is_detached_and_inject_exchange_persists() {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let client = OxenClient::new("http://localhost/api/ai", "key", "claude-opus-4-8");
        let mut agent = Agent::new(
            client,
            ToolRegistry::new(),
            store.clone(),
            session.clone(),
            AgentConfig::default(),
        )
        .unwrap();
        let before = store.messages(&session).unwrap().len();

        // The side agent lives in its own store/session: working it leaves the
        // parent session untouched.
        let mut side = agent.side_agent().unwrap();
        assert_ne!(side.session_id(), agent.session_id());
        assert_eq!(side.model(), agent.model());
        side.inject_exchange("scratch work", "scratch reply")
            .unwrap();
        assert_eq!(store.messages(&session).unwrap().len(), before);

        // Injecting into the real agent lands a settled pair in memory + store.
        agent
            .inject_exchange("Run a code review.", "## Findings\n(none)")
            .unwrap();
        let roles: Vec<_> = agent.messages().iter().map(|m| m.role.clone()).collect();
        assert_eq!(roles.last().unwrap(), "assistant");
        assert_eq!(roles[roles.len() - 2], "user");
        assert_eq!(store.messages(&session).unwrap().len(), before + 2);
    }

    #[tokio::test]
    async fn an_oversized_tool_result_is_parked_behind_a_handle() {
        use harness_tools::{CallContext, ToolError, TypedTool};

        /// A tool whose result is far past the cap.
        struct BigTool;
        #[derive(serde::Deserialize, schemars::JsonSchema)]
        struct NoArgs {}
        #[async_trait::async_trait]
        impl TypedTool for BigTool {
            const NAME: &'static str = "big";
            type Args = NoArgs;
            fn description(&self) -> &str {
                "big"
            }
            async fn run(&self, _: NoArgs, _call: &CallContext) -> Result<String, ToolError> {
                Ok((1..=5_000)
                    .map(|n| format!("row {n} of a very long listing"))
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
        }

        let mut server = mockito::Server::new_async().await;
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(crate::test_support::sse_tool_call(
                "call_big",
                "big",
                serde_json::json!({}),
            ))
            .expect(1)
            .create_async()
            .await;
        // The second request carries the parked head, never the whole thing.
        let second = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::AllOf(vec![
                mockito::Matcher::Regex("full_output".into()),
                mockito::Matcher::Regex("row 1 of a very long listing".into()),
            ]))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(crate::test_support::sse_prose(
                "read the head, parked the rest",
            ))
            .expect(1)
            .create_async()
            .await;

        let dir = tempfile::tempdir().unwrap();
        let mut tools =
            ToolRegistry::default_for_workspace(harness_tools::Workspace::new(dir.path()).unwrap());
        tools.register_typed(BigTool);
        let overflow = tools.overflow_store().cloned().unwrap();
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let mut agent = Agent::new(
            OxenClient::new(server.url(), "key", "claude-opus-4-8"),
            tools,
            store,
            session,
            AgentConfig {
                system_prompt: None,
                ..AgentConfig::default()
            },
        )
        .unwrap();
        let reply = agent.run_turn("list everything", |_| {}).await.unwrap();
        second.assert_async().await;
        assert_eq!(reply, "read the head, parked the rest");

        let tool_message = agent
            .messages()
            .iter()
            .find(|m| m.role == "tool")
            .and_then(|m| m.content_text())
            .unwrap();
        assert!(tool_message.contains("row 1 of a very long listing"));
        assert!(!tool_message.contains("row 4999 of a very long listing"));
        assert!(
            tool_message.contains("over the 30000-char cap"),
            "{tool_message}"
        );
        // The head stops on a whole row and names the line to resume at, so
        // the model's next slice picks up exactly there instead of guessing.
        let resume: usize = tool_message
            .split("continue with lines:\"")
            .nth(1)
            .and_then(|rest| rest.split('-').next())
            .and_then(|n| n.parse().ok())
            .expect("a resume line");
        let last_shown = tool_message
            .lines()
            .nth(resume - 2)
            .expect("the last shown line");
        assert!(
            last_shown.ends_with("of a very long listing"),
            "{last_shown}"
        );
        let hash = tool_message
            .split("<<ccr:")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .expect("a handle");
        assert!(overflow
            .get(hash)
            .unwrap()
            .contains("row 4999 of a very long listing"));
    }

    #[test]
    fn side_agents_use_the_configured_smol_role() {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "frontier");
        let client = OxenClient::new("http://localhost/api/ai", "key", "frontier");
        let agent = Agent::new(
            client,
            ToolRegistry::new(),
            store,
            session,
            AgentConfig {
                model: "frontier".into(),
                roles: crate::config::ModelRoles {
                    smol: Some("smol-reviewer".into()),
                    ..Default::default()
                },
                ..AgentConfig::default()
            },
        )
        .unwrap();

        assert_eq!(agent.side_agent().unwrap().model(), "smol-reviewer");
        assert_eq!(agent.model(), "frontier");
    }

    #[test]
    fn resume_loads_persisted_transcript_without_reseeding() {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        store
            .append_message(&session, &ChatMessage::system("be helpful"))
            .unwrap();
        store
            .append_message(&session, &ChatMessage::user("hello"))
            .unwrap();

        let client = OxenClient::new("http://localhost/api/ai", "key", "claude-opus-4-8");
        let agent = Agent::resume_from_store(
            client,
            ToolRegistry::new(),
            store.clone(),
            session.clone(),
            AgentConfig::default(),
        )
        .unwrap();

        // Exactly the two persisted messages — no extra system prompt seeded.
        assert_eq!(agent.session_id(), session);
        assert_eq!(agent.messages().len(), 2);
        assert_eq!(agent.messages()[0].role, "system");
        assert_eq!(agent.messages()[1].content_text().as_deref(), Some("hello"));
    }

    #[test]
    fn unanswered_tool_call_ids_finds_only_a_trailing_incomplete_round() {
        use harness_llm::types::{FunctionCall, ToolCall};
        let call = |id: &str| ToolCall {
            id: id.into(),
            kind: "function".into(),
            function: FunctionCall {
                name: "ask_user_question".into(),
                arguments: "{}".into(),
            },
        };
        // Ends on a call with no result at all.
        let dangling = vec![
            ChatMessage::user("hi"),
            ChatMessage::assistant_with_tools(String::new(), vec![call("c1"), call("c2")]),
        ];
        assert_eq!(
            unanswered_tool_call_ids(&dangling),
            Some(vec!["c1".to_string(), "c2".to_string()])
        );
        // One of two answered: only the other is missing.
        let half = [dangling.clone(), vec![ChatMessage::tool_result("c1", "ok")]].concat();
        assert_eq!(
            unanswered_tool_call_ids(&half),
            Some(vec!["c2".to_string()])
        );
        // Complete round, plain reply, user last: nothing to settle.
        let complete = [half.clone(), vec![ChatMessage::tool_result("c2", "ok")]].concat();
        assert_eq!(unanswered_tool_call_ids(&complete), None);
        assert_eq!(
            unanswered_tool_call_ids(&[ChatMessage::assistant("done")]),
            None
        );
        assert_eq!(unanswered_tool_call_ids(&[ChatMessage::user("hi")]), None);
        assert_eq!(unanswered_tool_call_ids(&[]), None);
    }

    #[test]
    fn regroup_tool_results_pulls_a_rounds_results_ahead_of_interleaved_messages() {
        use harness_llm::types::{FunctionCall, ToolCall};
        let call = |id: &str| ToolCall {
            id: id.into(),
            kind: "function".into(),
            function: FunctionCall {
                name: "generate_image".into(),
                arguments: "{}".into(),
            },
        };
        let texts = |messages: &[ChatMessage]| -> Vec<String> {
            messages
                .iter()
                .map(|m| m.content_text().unwrap_or_default())
                .collect()
        };
        // The shape older builds stored: each image right after its result.
        let mut interleaved = vec![
            ChatMessage::user("make two"),
            ChatMessage::assistant_with_tools("calls".into(), vec![call("c1"), call("c2")]),
            ChatMessage::tool_result("c1", "result 1"),
            ChatMessage::user("image 1"),
            ChatMessage::tool_result("c2", "result 2"),
            ChatMessage::user("image 2"),
            ChatMessage::assistant("done"),
            ChatMessage::user("next"),
        ];
        regroup_tool_results(&mut interleaved);
        assert_eq!(
            texts(&interleaved),
            ["make two", "calls", "result 1", "result 2", "image 1", "image 2", "done", "next"]
        );

        // Already in order: untouched, including a round with one result
        // and a follow-up, and a later round of its own.
        let ordered = vec![
            ChatMessage::user("go"),
            ChatMessage::assistant_with_tools("first".into(), vec![call("a")]),
            ChatMessage::tool_result("a", "result a"),
            ChatMessage::user("image a"),
            ChatMessage::assistant_with_tools("second".into(), vec![call("b")]),
            ChatMessage::tool_result("b", "result b"),
        ];
        let mut regrouped = ordered.clone();
        regroup_tool_results(&mut regrouped);
        assert_eq!(texts(&regrouped), texts(&ordered));
    }

    /// A chat stored with the interleaved shape goes out in an order the
    /// provider accepts, so it can be continued without touching its history.
    #[tokio::test]
    async fn a_transcript_with_interleaved_image_followups_is_sent_regrouped() {
        let mut server = mockito::Server::new_async().await;
        let ok = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::Regex(
                r#""tool_call_id":"c1".*"tool_call_id":"c2".*image 1.*image 2.*go on"#.into(),
            ))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(crate::test_support::sse_prose("picking up"))
            .expect(1)
            .create_async()
            .await;
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "m");
        let call = |id: &str| serde_json::json!({"id": id, "type": "function", "function": {"name": "generate_image", "arguments": "{}"}});
        for m in [
            serde_json::json!({"role": "user", "content": "make two"}),
            serde_json::json!({"role": "assistant", "tool_calls": [call("c1"), call("c2")]}),
            serde_json::json!({"role": "tool", "tool_call_id": "c1", "content": "result 1"}),
            serde_json::json!({"role": "user", "content": "image 1"}),
            serde_json::json!({"role": "tool", "tool_call_id": "c2", "content": "result 2"}),
            serde_json::json!({"role": "user", "content": "image 2"}),
        ] {
            store.append_message(&session, &m).unwrap();
        }
        let mut agent = Agent::resume_from_store(
            OxenClient::new(server.url(), "k", "m"),
            harness_tools::ToolRegistry::new(),
            store.clone(),
            session.clone(),
            AgentConfig {
                system_prompt: None,
                ..AgentConfig::default()
            },
        )
        .unwrap();

        let text = agent.run_turn("go on", |_| {}).await.unwrap();
        ok.assert_async().await;
        assert_eq!(text, "picking up");
        // The stored history is left as it was written.
        let stored = store
            .messages_typed_after::<ChatMessage>(&session, -1)
            .unwrap();
        assert_eq!(stored[3].content_text().as_deref(), Some("image 1"));
    }

    /// A stored transcript that stops on an unanswered tool call (the app
    /// closed while `ask_user_question` waited) resumes with a persisted,
    /// synthetic result for it, so the next turn is a valid request.
    #[tokio::test]
    async fn resume_settles_an_unanswered_tool_call_and_the_next_turn_goes_through() {
        let mut server = mockito::Server::new_async().await;
        let ok = server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::AllOf(vec![
                mockito::Matcher::Regex(r#""tool_call_id":"c1""#.into()),
                mockito::Matcher::Regex("interrupted before it produced a result".into()),
            ]))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(crate::test_support::sse_prose("picking up"))
            .expect(1)
            .create_async()
            .await;
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "m");
        for m in [
            serde_json::json!({"role": "user", "content": "which pricing?"}),
            serde_json::json!({"role": "assistant", "content": "asking", "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "ask_user_question", "arguments": "{}"}}]}),
        ] {
            store.append_message(&session, &m).unwrap();
        }
        let mut agent = Agent::resume_from_store(
            OxenClient::new(server.url(), "k", "m"),
            harness_tools::ToolRegistry::new(),
            store.clone(),
            session.clone(),
            AgentConfig {
                system_prompt: None,
                ..AgentConfig::default()
            },
        )
        .unwrap();
        // The settled result is in memory and on disk, flagged synthetic.
        let last = agent.messages().last().unwrap();
        assert_eq!(last.role, "tool");
        assert_eq!(last.tool_call_id.as_deref(), Some("c1"));
        let stored = store
            .messages_typed_after::<ChatMessage>(&session, -1)
            .unwrap();
        assert_eq!(stored.last().unwrap().tool_call_id.as_deref(), Some("c1"));
        // Resuming again does not stack a second result.
        let again = Agent::resume_from_store(
            OxenClient::new(server.url(), "k", "m"),
            harness_tools::ToolRegistry::new(),
            store.clone(),
            session.clone(),
            AgentConfig {
                system_prompt: None,
                ..AgentConfig::default()
            },
        )
        .unwrap();
        assert_eq!(
            again.messages().iter().filter(|m| m.role == "tool").count(),
            1
        );

        let text = agent.run_turn("go on", |_| {}).await.unwrap();
        ok.assert_async().await;
        assert_eq!(text, "picking up");
    }
}
