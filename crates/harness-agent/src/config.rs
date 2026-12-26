//! Configuration for an [`Agent`](crate::Agent): model, prompt, context
//! budgeting, attachments, compression, and the retry policy.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use harness_compress::CompressionMode;
use harness_core::DEFAULT_MODEL;
use harness_llm::{Backoff, LlmError, Transient};
use harness_permissions::PermissionGate;

use crate::prompt::default_system_prompt;

/// Backoff schedule for retrying model calls that fail transiently (provider
/// 5xx, rate limits, network blips — see [`harness_llm::LlmError::is_transient`]).
/// The waits come from [`harness_llm::Backoff`]: a blip doubles from
/// `base_delay` (1s → 2s → 4s by default) for `max_attempts` tries; a 429
/// rate limit doubles from `rate_limit_base_delay` (2s → … → 32s) for
/// `rate_limit_max_attempts` tries, since it clears on the server's clock,
/// not ours; and a server-sent `Retry-After` is obeyed over either schedule,
/// exactly, up to `max_retry_after`. Computed waits are jittered so parallel
/// lanes don't retry in lockstep. `max_attempts` counts the first try.
#[derive(Debug, Clone)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub base_delay: Duration,
    /// Attempts a 429 gets, first try included.
    pub rate_limit_max_attempts: u32,
    /// The first wait after a 429; doubles per attempt.
    pub rate_limit_base_delay: Duration,
    /// The longest any computed wait may be, whatever the base and attempt
    /// count multiply out to. Unbounded exponential backoff has a history
    /// of surprising people (a doubling schedule a few misconfigured
    /// attempts deep sleeps for hours); past a minute, waiting longer
    /// doesn't make a provider recover sooner. A `Retry-After` may exceed
    /// it, up to `max_retry_after`.
    pub max_delay: Duration,
    /// The longest server-sent `Retry-After` that is obeyed. A hint past it
    /// ends the retries on this model (falling back to the next one when
    /// configured) so the rate limit reaches the user instead of a silent
    /// minutes-long nap.
    pub max_retry_after: Duration,
    /// Models to fall back to, in order, once the attempts on the current
    /// model are spent and the failure still looks transient. A provider
    /// having a bad day shouldn't end the turn when another model is healthy;
    /// the switch is per-call, so the session model is unchanged.
    pub fallback_models: Vec<String>,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self::from_backoff(Backoff::default(), Vec::new())
    }
}

impl RetryPolicy {
    /// Give unattended work a full minute to clear a rate limit. Without a
    /// server hint, equal jitter can shorten the first five waits to 31s.
    /// The sixth wait adds 30–60s. Other transient failures keep their budget.
    pub fn unattended() -> Self {
        Self {
            rate_limit_max_attempts: 7,
            ..Self::default()
        }
    }

    /// A policy with `backoff`'s schedule and the given fallback models.
    pub fn from_backoff(backoff: Backoff, fallback_models: Vec<String>) -> Self {
        Self {
            max_attempts: backoff.max_attempts,
            base_delay: backoff.base_delay,
            rate_limit_max_attempts: backoff.rate_limit_max_attempts,
            rate_limit_base_delay: backoff.rate_limit_base_delay,
            max_delay: backoff.max_delay,
            max_retry_after: backoff.max_retry_after,
            fallback_models,
        }
    }

    fn backoff(&self) -> Backoff {
        Backoff {
            max_attempts: self.max_attempts,
            base_delay: self.base_delay,
            rate_limit_max_attempts: self.rate_limit_max_attempts,
            rate_limit_base_delay: self.rate_limit_base_delay,
            max_delay: self.max_delay,
            max_retry_after: self.max_retry_after,
        }
    }

    /// How many attempts (first try included) a failure like `error` gets on
    /// one model: the capacity budget for a 429 or 529, `max_attempts` otherwise.
    pub(crate) fn attempts_for(&self, error: &LlmError) -> u32 {
        match error.transient_kind() {
            Some(kind) => self.backoff().attempts_for(kind),
            None => self.max_attempts,
        }
    }

    /// How long to wait after the `attempt`-th try (1-based) failed with
    /// `error`, before jitter: the server's `Retry-After` when it sent one,
    /// else the failure kind's doubling schedule clamped to `max_delay`.
    /// `None` when the server asked for more than `max_retry_after`. The
    /// deterministic half of [`RetryPolicy::wait_after`], kept for tests.
    #[cfg(test)]
    pub(crate) fn delay_after(&self, attempt: u32, error: &LlmError) -> Option<Duration> {
        let kind = error.transient_kind().unwrap_or(Transient::Blip);
        self.backoff().delay_for(attempt, kind, error.retry_after())
    }

    /// The wait to actually sleep after the `attempt`-th failure: a computed
    /// delay jittered, a server hint obeyed exactly (see
    /// [`harness_llm::Backoff::wait_after`]). `None` means stop retrying.
    pub(crate) fn wait_after(&self, attempt: u32, error: &LlmError) -> Option<Duration> {
        let kind = error.transient_kind().unwrap_or(Transient::Blip);
        self.backoff()
            .wait_after(attempt, kind, error.retry_after())
    }
}

/// Which model does which kind of work.
///
/// One session model doing everything is the expensive default: a fleet lane
/// grepping for call sites, a review pass, and a compaction summary do not
/// need the model that writes the code. Each role falls back to the session
/// model when unset, so an unconfigured harness behaves exactly as before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The session model — normal turns.
    Default,
    /// Cheap and fast, for bulk mechanical work: fleet lanes, review steps.
    Smol,
    /// Compaction summaries, which re-read a whole elided span.
    Summary,
    /// The codebase study game: writing and grading quiz questions. Falls
    /// back to `Smol` before the session model, since it is the same kind of
    /// cheap side work.
    Study,
}

/// Per-role model overrides. Empty by default: no routing at all.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelRoles {
    pub smol: Option<String>,
    pub summary: Option<String>,
    pub study: Option<String>,
}

impl ModelRoles {
    /// The model for `role`, falling back to `session_model` when that role
    /// has no override.
    pub fn resolve<'a>(&'a self, role: Role, session_model: &'a str) -> &'a str {
        let configured = match role {
            Role::Default => None,
            Role::Smol => self.smol.as_deref(),
            Role::Summary => self.summary.as_deref(),
            Role::Study => self.study.as_deref().or(self.smol.as_deref()),
        };
        configured.unwrap_or(session_model)
    }
}

/// Reasoning efforts for work that doesn't need the session's full thinking,
/// each sent as the request's `reasoning_effort`. `None` sends nothing, which
/// leaves the model's default. An endpoint that refuses a level gets the call
/// again without one (see `OxenClient::stream_chat`).
#[derive(Debug, Clone, Default)]
pub struct RoleEfforts {
    /// Compaction summaries that re-read the elided span from scratch.
    pub summary: Option<String>,
    /// One-shot side tasks (study questions, theme generation).
    pub side: Option<String>,
    /// Detached subagents: fleet lanes, review passes, side agents. `None`
    /// keeps the parent's effort.
    pub subagent: Option<String>,
}

/// A hard ceiling on what one session may spend, in tokens (prompt +
/// completion, provider-reported where available). Token-denominated rather
/// than dollars so it works for unpriced endpoints too; hosts with a pricing
/// catalog can convert a dollar cap into tokens at the session's rates.
#[derive(Debug, Clone, Copy)]
pub struct SessionBudget {
    /// Cumulative tokens after which the session refuses further model calls.
    pub max_session_tokens: usize,
    /// Percentage of the ceiling at which a warning is logged (soft line).
    pub warn_at_percent: u8,
}

impl SessionBudget {
    /// A budget with the default 80% warning line.
    pub fn new(max_session_tokens: usize) -> Self {
        Self {
            max_session_tokens,
            warn_at_percent: 80,
        }
    }

    /// The token count at which the soft warning fires.
    pub(crate) fn warn_threshold(&self) -> usize {
        self.max_session_tokens / 100 * usize::from(self.warn_at_percent.min(100))
    }
}

/// Configuration for an [`Agent`](crate::Agent).
#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub model: String,
    pub system_prompt: Option<String>,
    /// Context window in tokens. `None` derives it from the model name; set it
    /// explicitly for locally-served models whose `llama-server` context is
    /// smaller than the model's theoretical maximum.
    pub context_window: Option<usize>,
    /// Tokens to keep free for the model's reply when budgeting the prompt,
    /// and the `max_tokens` each request asks for. `None` picks it from what
    /// is known about the model (see [`Self::effective_response_reserve`]);
    /// set it for a caller that wants a specific reply ceiling.
    pub response_reserve: Option<usize>,
    /// The model's maximum reply size in tokens, when known (reported by the
    /// endpoint's model catalog). Caps the per-request `max_tokens` so the
    /// harness never asks a model for more output than it can produce.
    pub max_output_tokens: Option<usize>,
    /// Whether the model accepts image input, when the endpoint's catalog
    /// has said. `Some(false)` (a known text-only model) makes the agent
    /// replace every image part with a short note before sending, instead of
    /// letting the provider reject the whole request. `None` = unknown:
    /// images are sent as-is.
    pub accepts_images: Option<bool>,
    /// The provider service tier the session model runs on (e.g.
    /// `"ultrafast"`), when the chat opted into one. Sent only on calls to
    /// [`Self::model`] itself: a fallback or summary model may not offer the
    /// tier, and it bills at its own (higher) rates.
    pub service_tier: Option<String>,
    /// Maximum approximate text retained in the active model context. Verbatim
    /// history remains on disk; older turns are compacted before this grows
    /// without bound even when the provider advertises a very large window.
    pub max_resident_context_chars: usize,
    /// Project root under which image/PDF attachments are stored on disk (so the
    /// transcript records a relative path, not inline base64). `None` keeps the
    /// legacy behavior of inlining attachments as data URIs.
    pub attachment_root: Option<PathBuf>,
    /// Durable project PDFs/images attached automatically to the first user
    /// prompt in a new chat. Text project context stays on disk and is read on
    /// demand with `read_file`.
    pub initial_attachments: Vec<PathBuf>,
    /// Context compression for outbound requests (see [`harness_compress`]):
    /// `Off` sends the transcript as-is, `Audit` measures would-be savings
    /// without changing anything, `On` compresses stale tool output and
    /// registers the `retrieve_original` tool so nothing is unrecoverable.
    pub compression: CompressionMode,
    /// Prompt-cache breakpoint shaping for outbound requests (see
    /// [`crate::cache`]). Defaults to `Auto`: marked only for model families
    /// known to honor `cache_control`, ignored harmlessly elsewhere.
    pub prompt_cache: crate::cache::PromptCacheMode,
    /// How long the provider keeps a cached prompt prefix after the last
    /// request that used it. A request sent after a longer silence is billed
    /// in full whatever it holds, so compaction that would otherwise cost a
    /// cache miss is free just then (see `Agent::fit_context`). Five minutes
    /// is Anthropic's default lifetime, and about where Gemini's implicit
    /// cache starts missing.
    pub prompt_cache_ttl: std::time::Duration,
    /// Per-role model overrides (see [`ModelRoles`]). Unset roles use the
    /// session model — correct but expensive: a compaction summary re-reads a
    /// whole elided span, and a fleet lane greps, neither of which needs the
    /// model that writes the code.
    pub roles: ModelRoles,
    /// How hard this agent's own turn calls ask the model to think (see
    /// `ChatRequest::reasoning_effort`). `None` leaves the model's default.
    /// A compaction summary read off the cached prefix asks the same, since
    /// a different thinking setting would miss the cache it exists to read.
    pub reasoning_effort: Option<String>,
    /// Per-role reasoning efforts (see [`RoleEfforts`]).
    pub efforts: RoleEfforts,
    /// Where to append the developer request log (JSONL, one entry per model
    /// call — prompt size, cache-prefix diff, latency, retries, and the
    /// provider's reported usage including cached tokens). `None` disables it.
    /// Best-effort like the error log; never affects the turn.
    pub request_log: Option<PathBuf>,
    /// Hard session spend ceiling (see [`SessionBudget`]). `None` (the
    /// default) enforces nothing. When set, a turn that would exceed it stops
    /// gracefully with an explanation instead of silently running on.
    pub budget: Option<SessionBudget>,
    /// How transient model-call failures are retried before the turn errors.
    pub retry: RetryPolicy,
    /// Where to append the developer error log (JSONL, one entry per retry
    /// attempt and per failed turn — see `crate::errlog`). `None` disables
    /// it. Writing is best-effort: log failures never affect the turn.
    pub error_log: Option<PathBuf>,
    /// The permission gate consulted before every tool call (classification,
    /// approval prompts, circuit breakers — see `harness-permissions`).
    /// `None` runs tools ungated. Subagents automatically get the gate's
    /// non-interactive [`for_subagent`] form (see `subagent_tools`' reasoning).
    ///
    /// [`for_subagent`]: harness_permissions::PermissionGate::for_subagent
    pub permissions: Option<Arc<PermissionGate>>,
    /// A cap on model rounds per turn (see [`RoundBudget`]). `None` (the
    /// default for the interactive session) runs until the model stops on
    /// its own; subagents get one so a lane that never converges can't run
    /// away with the fleet.
    pub round_budget: Option<RoundBudget>,
    /// Advisory wall time for a turn. The caller enforces its own deadline.
    pub time_budget: Option<Duration>,
    /// Give unattended editing turns one chance to verify an unchecked change.
    pub remind_verification: bool,
    /// How far down the tree this agent sits: 0 is the session's own agent,
    /// 1 a lane it spawned, 2 a lane of that lane. Set by
    /// [`AgentConfig::for_subagent`].
    pub depth: u8,
    /// The deepest level allowed. A lane at `depth < max_depth` may spawn
    /// its own fleet; one at the cap is a leaf with no spawn tools. Two is
    /// root → orchestrating lanes → leaves; deeper mostly buys cost variance.
    pub max_depth: u8,
    /// The wallet every lane of a root turn shares (see [`crate::tree`]).
    /// `None` on a root that never spawns; the fleet spawner creates one
    /// when the host didn't.
    pub tree: Option<Arc<crate::tree::TreeBudget>>,
    /// Workspace checkpoints for this agent's turns (see
    /// [`crate::checkpoint`]), shared with its lanes. `None` (the default)
    /// takes none: a host opts a session in.
    pub checkpoints: Option<Arc<crate::checkpoint::TurnCheckpoints>>,
    /// Inline result limit in characters. Reads and commands share this limit
    /// in UTF-8 bytes, scaled to fit the remaining prompt. Reads page at
    /// the source when possible. Other large results get a preview and a
    /// `<<ccr:HASH>>` retrieval handle. Zero disables both policies.
    pub tool_result_cap: usize,
    /// Why a local model was stopped by the memory guard, if the host knows:
    /// asked with the model id when a loopback endpoint refuses a connection,
    /// so the failure can say the memory guard stopped it instead of
    /// surfacing a bare connection error. `None` leaves the generic message.
    pub local_stop_reason: Option<LocalStopReason>,
    /// Current per-token rates by billing key, asked once per model call so
    /// the usage ledger freezes what the call cost. `None` records tokens
    /// only, and readers price those rows later from whatever catalog they
    /// have.
    pub price_book: Option<PriceBook>,
    /// Which lineup and stage this agent's calls are ledgered under. Empty
    /// outside a lineup. Subagents inherit it, so a review lane's spend lands
    /// on the review stage.
    pub usage_tags: UsageTags,
    /// How to reach a model other than the session's: its client and its
    /// limits. Asked whenever a subagent runs on a different model (a role
    /// model, a lineup stage), so the call goes to that model's endpoint
    /// with that model's context window. `None` sends every model to the
    /// session's client with unknown limits.
    pub endpoints: Option<Endpoints>,
}

/// Where a model is served and what it can take, as far as the host knows.
#[derive(Debug, Clone)]
pub struct ModelEndpoint {
    /// The client that reaches the model, or `None` when the session's own
    /// client does (the usual case: one endpoint serving many models).
    pub client: Option<harness_llm::OxenClient>,
    /// Context window in tokens; `None` derives it from the model's name.
    pub context_window: Option<usize>,
    /// The model's maximum reply size; `None` keeps the small safe reserve.
    pub max_output_tokens: Option<usize>,
    /// Whether the model reads images; `None` is unknown (images are sent).
    pub accepts_images: Option<bool>,
    /// Why the model can't be called right now, when it can't: its calls
    /// then fail with this reason instead of going to the session's
    /// endpoint, which serves some other model.
    pub unavailable: Option<String>,
}

/// The lookup an [`Endpoints`] wraps: model id → where and how it runs.
pub type EndpointLookup = Arc<dyn Fn(&str) -> Option<ModelEndpoint> + Send + Sync>;

/// The host's directory of models (see [`AgentConfig::endpoints`]). It
/// answers without starting anything: a local model that isn't loaded yet is
/// the host's to load before the work that needs it.
///
/// A newtype so [`AgentConfig`] keeps its `Debug` derive.
#[derive(Clone)]
pub struct Endpoints(EndpointLookup);

impl std::fmt::Debug for Endpoints {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Endpoints(..)")
    }
}

impl Endpoints {
    pub fn new(lookup: impl Fn(&str) -> Option<ModelEndpoint> + Send + Sync + 'static) -> Self {
        Self(Arc::new(lookup))
    }

    pub fn get(&self, model: &str) -> Option<ModelEndpoint> {
        (self.0)(model)
    }
}

/// A lineup stage as an agent runs it: which stage, on which model, thinking
/// how hard, on which service tier.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StageModel {
    /// The stage's name (`"plan"`, `"review"`, …), as ledgered.
    pub stage: String,
    pub model: String,
    pub effort: Option<String>,
    pub tier: Option<String>,
}

/// Where in a lineup an agent's spend belongs (see `plans/lineups.md`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageTags {
    /// The lineup's name, or empty for a single-model chat.
    pub lineup: String,
    /// The stage making the calls (`"plan"`, `"implement"`, …), or empty.
    pub stage: String,
}

/// The lookup a [`PriceBook`] wraps: billing key (`model` or `model@tier`)
/// → the rates in force now.
pub type RateLookup =
    Arc<dyn Fn(&str) -> Option<harness_core::pricing::ModelPricing> + Send + Sync>;

/// Current model rates, as the host knows them (see
/// [`AgentConfig::price_book`]). A host that knows a model is free (one
/// running on this machine) answers with zero rates; `None` means the rate
/// is unknown, which the ledger records as unknown rather than as free.
///
/// A newtype so [`AgentConfig`] keeps its `Debug` derive.
#[derive(Clone)]
pub struct PriceBook(RateLookup);

impl std::fmt::Debug for PriceBook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PriceBook(..)")
    }
}

impl PriceBook {
    pub fn new(
        lookup: impl Fn(&str) -> Option<harness_core::pricing::ModelPricing> + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(lookup))
    }

    /// The rates for `billing_key`, if known.
    pub fn rate(&self, billing_key: &str) -> Option<harness_core::pricing::ModelPricing> {
        (self.0)(billing_key)
    }
}

/// The lookup a [`LocalStopReason`] wraps: model id → the guard's reason.
pub type StopReasonLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Why a local model was stopped by the memory guard, if the host knows:
/// asked with the model id when a loopback endpoint refuses a connection, so
/// the failure can say the memory guard stopped it instead of surfacing a
/// bare connection error. `None` leaves the generic message.
///
/// A newtype so [`AgentConfig`] keeps its `Debug` derive.
#[derive(Clone)]
pub struct LocalStopReason(StopReasonLookup);

impl std::fmt::Debug for LocalStopReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LocalStopReason(..)")
    }
}

impl LocalStopReason {
    pub fn new(lookup: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> Self {
        Self(Arc::new(lookup))
    }

    /// The guard's reason for stopping `model`, if it stopped it recently.
    pub fn get(&self, model: &str) -> Option<String> {
        (self.0)(model)
    }
}

/// A soft cap on how many model rounds one turn may take.
///
/// At `wrap_up_at` rounds the model is told to finish the current step and
/// report; at `stop_at` the turn ends with whatever it has, the same way
/// the loop guard ends an unproductive turn. Both are counts of model
/// calls, which is what a runaway lane actually spends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoundBudget {
    pub wrap_up_at: u32,
    pub stop_at: u32,
}

impl RoundBudget {
    /// The budget every side agent (fleet lane, review step) runs under.
    pub const SUBAGENT: RoundBudget = RoundBudget {
        wrap_up_at: 40,
        stop_at: 60,
    };
}

impl AgentConfig {
    /// The configuration a detached subagent — a `side_agent`, a fleet lane —
    /// runs under, derived from its parent's. One builder for every subagent
    /// path, so the two can't drift on policy:
    ///
    /// - the model is routed through the `smol` role (lanes read and grep far
    ///   more than they write, and there are N of them);
    /// - the project's binary context is not re-attached (the parent's first
    ///   prompt already carried it; N lanes re-uploading every PDF is pure
    ///   cost);
    /// - the permission gate is demoted to its non-interactive form (a lane
    ///   can't drive the host's single approval prompt);
    /// - a round budget is installed, so a lane that never converges is
    ///   stopped instead of spending the fleet's whole allowance;
    /// - the system prompt gains the lane or leaf appendix for its depth
    ///   (see [`crate::prompt::subagent_appendix`]);
    /// - stale tool output is compressed out of its requests unless the
    ///   parent switched compression off entirely, and its resident context
    ///   is capped at `LANE_RESIDENT_CHARS`: a lane reads page after page
    ///   and re-sends every one on every round, which is where a fleet's
    ///   tokens went before either;
    /// - it sits one level deeper in the tree and shares the tree budget.
    pub fn for_subagent(&self) -> AgentConfig {
        let mut config = self.clone();
        if config.compression != CompressionMode::Off {
            config.compression = CompressionMode::On;
        }
        config.max_resident_context_chars =
            config.max_resident_context_chars.min(LANE_RESIDENT_CHARS);
        let lane_model = config.roles.resolve(Role::Smol, &config.model).to_owned();
        config.seat_on(&lane_model);
        // A tier is the chat's own opt-in to pricier calls; a fleet of lanes
        // would multiply it without anyone having chosen that.
        config.service_tier = None;
        if let Some(effort) = &self.efforts.subagent {
            config.reasoning_effort = Some(effort.clone());
        }
        config.initial_attachments.clear();
        config.permissions = config.permissions.map(|gate| Arc::new(gate.for_subagent()));
        config.round_budget = Some(RoundBudget::SUBAGENT);
        config.time_budget = None;
        config.remind_verification = false;
        config.depth = self.depth.saturating_add(1);
        let appendix = crate::prompt::subagent_appendix(config.depth, config.max_depth);
        let leaf = !config.may_spawn();
        config.system_prompt = config.system_prompt.map(|p| {
            // A leaf has no agent tools; the delegation guideline would
            // order it to use tools its registry rejects.
            let mut prompt = if leaf {
                crate::prompt::strip_delegation_sections(&p)
            } else {
                p
            };
            prompt.push_str(appendix);
            prompt
        });
        config
    }

    /// Put this configuration on `model`. A different model has different
    /// limits, so the session model's catalog facts are replaced by that
    /// model's (from [`Self::endpoints`]), or cleared when the host doesn't
    /// know them: a guess from the model's name beats another model's
    /// numbers. A no-op for the model already in place.
    fn seat_on(&mut self, model: &str) {
        if self.model == model {
            return;
        }
        let known = self.endpoints.as_ref().and_then(|e| e.get(model));
        self.context_window = known.as_ref().and_then(|e| e.context_window);
        self.max_output_tokens = known.as_ref().and_then(|e| e.max_output_tokens);
        self.accepts_images = known.as_ref().and_then(|e| e.accepts_images);
        self.model = model.to_owned();
    }

    /// The client `model`'s calls go through: its own endpoint when the host
    /// lists one (a local model beside a cloud chat, or the reverse), else
    /// `session`, the client the session model uses. Fails when the host
    /// says the model can't be reached, rather than sending its name to an
    /// endpoint that serves something else.
    pub fn client_for(
        &self,
        model: &str,
        session_model: &str,
        session: &harness_llm::OxenClient,
    ) -> Result<harness_llm::OxenClient, crate::AgentError> {
        if model == session_model {
            return Ok(session.clone());
        }
        let Some(endpoint) = self.endpoints.as_ref().and_then(|e| e.get(model)) else {
            return Ok(session.clone());
        };
        if let Some(reason) = endpoint.unavailable {
            return Err(crate::AgentError::ModelUnavailable {
                model: model.to_owned(),
                reason,
            });
        }
        Ok(endpoint.client.unwrap_or_else(|| session.clone()))
    }

    /// [`Self::for_subagent`] for one stage of a lineup: the subagent runs on
    /// the stage's model, effort and tier instead of the `smol` role, and its
    /// spend is ledgered under the stage. The tier is kept here, unlike a
    /// fleet's, because a lineup names it per stage on purpose.
    pub fn for_stage(&self, stage: &StageModel) -> AgentConfig {
        let mut config = self.for_subagent();
        // `for_subagent` routed to the smol role; start again from the
        // session model so limits are looked up for the stage's model.
        config.model = self.model.clone();
        config.context_window = self.context_window;
        config.max_output_tokens = self.max_output_tokens;
        config.accepts_images = self.accepts_images;
        config.seat_on(&stage.model);
        if stage.effort.is_some() {
            config.reasoning_effort = stage.effort.clone();
        }
        config.service_tier = stage.tier.clone().filter(|t| !t.is_empty());
        config.usage_tags.stage = stage.stage.clone();
        config
    }

    /// Whether an agent at this depth may spawn lanes of its own.
    pub fn may_spawn(&self) -> bool {
        self.depth < self.max_depth
    }

    /// The reply-size cap actually used for requests and prompt budgeting:
    /// the configured reserve, clamped down to the model's reported maximum
    /// output when the catalog knows it (a cap above what the model can
    /// produce would either error or silently mislead the budget).
    ///
    /// With no configured reserve, a model whose ceiling is known gets room
    /// for a whole file in one tool call; an unknown model keeps the small
    /// reserve every endpoint accepts.
    pub fn effective_response_reserve(&self) -> usize {
        let ceiling = self.max_output_tokens.filter(|&max| max > 0);
        let wanted = self.response_reserve.unwrap_or(match ceiling {
            Some(_) => KNOWN_MODEL_RESPONSE_RESERVE,
            None => UNKNOWN_MODEL_RESPONSE_RESERVE,
        });
        ceiling.map_or(wanted, |max| wanted.min(max))
    }
}

/// The reply ceiling for a model the catalog knows nothing about: small
/// enough that no endpoint rejects it as more than the model can produce.
pub const UNKNOWN_MODEL_RESPONSE_RESERVE: usize = 4096;

/// The reply ceiling for a model whose maximum output is known (and at least
/// this large). A reply is one tool call's whole arguments, so this is the
/// largest file `write_file` can carry in one go; 4096 tokens could not hold
/// a single HTML page, and a reply cut off there arrives with nothing in it.
pub const KNOWN_MODEL_RESPONSE_RESERVE: usize = 32_000;

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            model: DEFAULT_MODEL.to_string(),
            // Web search off by default: only callers that actually register the
            // tool should advertise it (see `default_system_prompt`).
            system_prompt: Some(default_system_prompt(false)),
            context_window: None,
            response_reserve: None,
            max_output_tokens: None,
            accepts_images: None,
            service_tier: None,
            max_resident_context_chars: 1_000_000,
            attachment_root: None,
            initial_attachments: Vec::new(),
            compression: CompressionMode::Off,
            prompt_cache: crate::cache::PromptCacheMode::default(),
            prompt_cache_ttl: std::time::Duration::from_secs(300),
            roles: ModelRoles::default(),
            reasoning_effort: None,
            efforts: RoleEfforts::default(),
            request_log: None,
            budget: None,
            retry: RetryPolicy::default(),
            error_log: None,
            permissions: None,
            round_budget: None,
            time_budget: None,
            remind_verification: false,
            depth: 0,
            max_depth: 2,
            tree: None,
            checkpoints: None,
            tool_result_cap: DEFAULT_TOOL_RESULT_CAP,
            local_stop_reason: None,
            price_book: None,
            usage_tags: UsageTags::default(),
            endpoints: None,
        }
    }
}

/// The most text a lane keeps resident before compacting, about 75k
/// tokens: enough to hold a task's worth of reading, small enough that a
/// lane can't grow a six-figure context it re-sends every round.
pub const LANE_RESIDENT_CHARS: usize = 300_000;

/// The default [`AgentConfig::tool_result_cap`]: about 7.5k tokens, so a
/// whole file or build log still reads inline while a repository dump or a
/// giant grep is parked.
pub const DEFAULT_TOOL_RESULT_CAP: usize = 30_000;

#[cfg(test)]
mod tests {
    use super::*;

    /// A host that knows one other model, `small`, served somewhere else.
    fn endpoints() -> Endpoints {
        Endpoints::new(|model| {
            (model == "small" || model == "reviewer").then(|| ModelEndpoint {
                client: Some(harness_llm::OxenClient::new(
                    "http://other-endpoint",
                    "k",
                    model,
                )),
                context_window: Some(64_000),
                max_output_tokens: Some(8_000),
                accepts_images: Some(false),
                unavailable: None,
            })
        })
    }

    fn parent() -> AgentConfig {
        AgentConfig {
            model: "big".into(),
            context_window: Some(1_000_000),
            max_output_tokens: Some(64_000),
            accepts_images: Some(true),
            ..AgentConfig::default()
        }
    }

    #[test]
    fn a_lane_on_another_model_gets_that_models_limits_and_endpoint() {
        let session = harness_llm::OxenClient::new("http://session-endpoint", "k", "big");
        let mut config = parent();
        config.roles.smol = Some("small".into());

        // The host knows nothing about `small`: its limits are unknown, never
        // the session model's, and it goes to the session's client.
        let lane = config.for_subagent();
        assert_eq!(lane.model, "small");
        assert_eq!(
            (
                lane.context_window,
                lane.max_output_tokens,
                lane.accepts_images
            ),
            (None, None, None)
        );
        assert_eq!(
            config
                .client_for("small", "big", &session)
                .unwrap()
                .base_url(),
            "http://session-endpoint"
        );

        // The host lists it: the lane budgets for its window, won't be sent
        // images it can't read, and its calls go to its own endpoint.
        config.endpoints = Some(endpoints());
        let lane = config.for_subagent();
        assert_eq!(
            (
                lane.context_window,
                lane.max_output_tokens,
                lane.accepts_images
            ),
            (Some(64_000), Some(8_000), Some(false))
        );
        assert_eq!(
            config
                .client_for("small", "big", &session)
                .unwrap()
                .base_url(),
            "http://other-endpoint"
        );
        // The session model never leaves the session's client.
        assert_eq!(
            config
                .client_for("big", "big", &session)
                .unwrap()
                .base_url(),
            "http://session-endpoint"
        );

        // A model the host knows but can't reach fails by name, instead of
        // being sent to the session's endpoint.
        config.endpoints = Some(Endpoints::new(|model| {
            Some(ModelEndpoint {
                client: None,
                context_window: None,
                max_output_tokens: None,
                accepts_images: None,
                unavailable: Some(format!("{model} isn't loaded")),
            })
        }));
        let error = config
            .client_for("small", "big", &session)
            .unwrap_err()
            .to_string();
        assert_eq!(error, "small can't be reached: small isn't loaded");
    }

    #[test]
    fn a_lane_on_the_session_model_keeps_the_sessions_limits() {
        let mut config = parent();
        config.endpoints = Some(endpoints());
        let lane = config.for_subagent();
        assert_eq!(lane.model, "big");
        assert_eq!(lane.context_window, Some(1_000_000));
        assert_eq!(lane.accepts_images, Some(true));
    }

    #[test]
    fn a_stage_subagent_runs_on_the_stage_not_the_smol_role() {
        let mut config = parent();
        config.endpoints = Some(endpoints());
        config.roles.smol = Some("small".into());
        config.service_tier = Some("ultrafast".into());
        config.reasoning_effort = Some("high".into());
        config.usage_tags.lineup = "frugal".into();

        let review = config.for_stage(&StageModel {
            stage: "review".into(),
            model: "reviewer".into(),
            effort: Some("medium".into()),
            tier: None,
        });
        assert_eq!(review.model, "reviewer");
        assert_eq!(review.context_window, Some(64_000));
        assert_eq!(review.reasoning_effort.as_deref(), Some("medium"));
        // The chat's own tier does not leak onto another model.
        assert_eq!(review.service_tier, None);
        assert_eq!(
            (
                review.usage_tags.lineup.as_str(),
                review.usage_tags.stage.as_str()
            ),
            ("frugal", "review")
        );
        // Still a subagent: budgeted rounds, one level deeper.
        assert_eq!(review.round_budget, Some(RoundBudget::SUBAGENT));
        assert_eq!(review.depth, config.depth + 1);

        // A stage on the session's own model keeps the session's limits,
        // and a stage with no effort of its own keeps the subagent's.
        let same = config.for_stage(&StageModel {
            stage: "verify".into(),
            model: "big".into(),
            effort: None,
            tier: Some("ultrafast".into()),
        });
        assert_eq!(same.context_window, Some(1_000_000));
        assert_eq!(same.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(same.service_tier.as_deref(), Some("ultrafast"));
    }

    #[test]
    fn a_subagent_thinks_at_the_subagent_effort_or_else_its_parents() {
        let parent = AgentConfig {
            reasoning_effort: Some("high".into()),
            ..AgentConfig::default()
        };
        assert_eq!(
            parent.for_subagent().reasoning_effort.as_deref(),
            Some("high")
        );
        let routed = AgentConfig {
            efforts: RoleEfforts {
                subagent: Some("low".into()),
                ..Default::default()
            },
            ..parent
        };
        let lane = routed.for_subagent();
        assert_eq!(lane.reasoning_effort.as_deref(), Some("low"));
        // A lane's own lanes are routed the same way.
        assert_eq!(lane.for_subagent().reasoning_effort.as_deref(), Some("low"));
    }

    #[test]
    fn an_unset_role_uses_the_session_model() {
        let roles = ModelRoles::default();
        assert_eq!(roles.resolve(Role::Smol, "opus"), "opus");
        assert_eq!(roles.resolve(Role::Summary, "opus"), "opus");
    }

    #[test]
    fn a_configured_role_routes_away_from_the_session_model() {
        let roles = ModelRoles {
            smol: Some("haiku".into()),
            summary: None,
            study: None,
        };
        assert_eq!(roles.resolve(Role::Smol, "opus"), "haiku");
        // Roles are independent: configuring one doesn't route the others.
        assert_eq!(roles.resolve(Role::Summary, "opus"), "opus");
        assert_eq!(roles.resolve(Role::Default, "opus"), "opus");
    }

    #[test]
    fn the_study_role_falls_back_to_smol_then_the_session_model() {
        let unset = ModelRoles::default();
        assert_eq!(unset.resolve(Role::Study, "opus"), "opus");
        let via_smol = ModelRoles {
            smol: Some("haiku".into()),
            ..Default::default()
        };
        assert_eq!(via_smol.resolve(Role::Study, "opus"), "haiku");
        let own = ModelRoles {
            smol: Some("haiku".into()),
            study: Some("flash".into()),
            ..Default::default()
        };
        assert_eq!(own.resolve(Role::Study, "opus"), "flash");
    }

    #[test]
    fn a_subagent_compresses_and_compacts_sooner_than_its_parent() {
        let parent = AgentConfig {
            compression: CompressionMode::Audit,
            ..AgentConfig::default()
        };
        let lane = parent.for_subagent();
        assert_eq!(
            lane.compression,
            CompressionMode::On,
            "audit measures; a lane acts"
        );
        assert_eq!(lane.max_resident_context_chars, LANE_RESIDENT_CHARS);

        // An explicit off stays off: the user turned it off for a reason.
        let off = AgentConfig {
            compression: CompressionMode::Off,
            ..AgentConfig::default()
        }
        .for_subagent();
        assert_eq!(off.compression, CompressionMode::Off);

        // A parent already tighter than the lane ceiling is not loosened.
        let tight = AgentConfig {
            max_resident_context_chars: 50_000,
            ..AgentConfig::default()
        }
        .for_subagent();
        assert_eq!(tight.max_resident_context_chars, 50_000);
    }

    #[test]
    fn retry_delay_doubles_then_clamps() {
        let policy = RetryPolicy::default(); // 1s base
        let blip = LlmError::api(502, "boom");
        assert_eq!(policy.delay_after(1, &blip), Some(Duration::from_secs(1)));
        assert_eq!(policy.delay_after(2, &blip), Some(Duration::from_secs(2)));
        assert_eq!(policy.delay_after(3, &blip), Some(Duration::from_secs(4)));
        // A deep (or misconfigured) attempt count must never produce an
        // hours-long sleep — the clamp holds even where 2^n overflows.
        assert_eq!(policy.delay_after(10, &blip), Some(Duration::from_secs(60)));
        assert_eq!(
            policy.delay_after(u32::MAX, &blip),
            Some(Duration::from_secs(60))
        );
    }

    #[test]
    fn a_rate_limit_waits_longer_and_gets_more_tries_than_a_blip() {
        let policy = RetryPolicy::default();
        let blip = LlmError::api(502, "boom");
        let limited = LlmError::api(429, "slow down");
        assert_eq!(policy.attempts_for(&blip), 4);
        assert_eq!(policy.attempts_for(&limited), 6);
        assert_eq!(
            policy.delay_after(1, &limited),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            policy.delay_after(4, &limited),
            Some(Duration::from_secs(16))
        );
        // A non-transient error gets the plain budget (it won't be retried
        // anyway, but the count still has to be sane for the report).
        assert_eq!(policy.attempts_for(&LlmError::api(401, "nope")), 4);
    }

    #[test]
    fn a_servers_retry_after_overrides_the_schedule() {
        let policy = RetryPolicy::default();
        let limited = LlmError::Api {
            status: 429,
            message: "slow down".into(),
            body: String::new(),
            retry_after: Some(Duration::from_secs(9)),
        };
        assert_eq!(
            policy.delay_after(1, &limited),
            Some(Duration::from_secs(9))
        );
        assert_eq!(
            policy.delay_after(5, &limited),
            Some(Duration::from_secs(9))
        );
    }
}
