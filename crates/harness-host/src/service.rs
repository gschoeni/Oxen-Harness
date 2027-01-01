//! [`SessionService`] — the multi-session orchestration every host shares:
//! building, resuming, caching, and evicting per-session agents; driving
//! turns onto the protocol event stream; and delivering client answers back
//! to parked round-trips.
//!
//! The agents map is a cache, never the source of truth — every message is
//! persisted as it's made, so an evicted chat rehydrates from the store via
//! [`SessionService::agent_or_build`] and continues exactly where it left
//! off. Hosts reach agents only through the methods here, which keep the
//! locking discipline in one place: hold the map lock briefly to look an
//! agent up; a turn holds only its own session's lock.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};

use harness_agent::{Agent, AgentConfig, AgentEvent};
use harness_llm::{Attachment, OxenClient};
use harness_local::{fit, llama_server_path, LocalServer, ModelStore};
use harness_permissions::PermissionMode;
use harness_protocol::{ProtocolEvent, SessionInfo, SessionView};
use harness_store::{
    HistoryError, HistoryStore, SessionEndpoint, SessionMeta, SessionSummary, MODE_CLOUD,
    MODE_LOCAL, SERVICE_TIER_STATE,
};
use harness_tools::{AskUserTool, CanvasTool, ToolRegistry, Workspace};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::bridges::{
    HostApprover, HostAsker, HostCanvasSink, HostFleetSink, HostViewerSink, NoScreenshotLens,
    NullAsker, NullCanvasSink, NullFleetSink, NullPreviewLens, NullPreviewSink, NullViewerSink,
    ProtocolPreviewSink,
};
use crate::{translate, EventSink, PendingApprovals, PendingQuestions};

/// The media files a stored user message carried, in order, resolved
/// against `root`: images the attachment store wrote under the project, and
/// the video/audio its notes name. Inline (`data:`) and remote images have
/// no file to point a chip at.
fn stored_media(content: &harness_llm::MessageContent, root: &Path) -> Vec<PathBuf> {
    let harness_llm::MessageContent::Parts(parts) = content else {
        return Vec::new();
    };
    parts
        .iter()
        .filter_map(|part| match part {
            harness_llm::ContentPart::ImageUrl { image_url } => {
                let url = image_url.url.as_str();
                let remote = ["data:", "http://", "https://"]
                    .iter()
                    .any(|p| url.starts_with(p));
                (!remote).then_some(url)
            }
            harness_llm::ContentPart::Text { text } => harness_llm::saved_media_path(text),
            harness_llm::ContentPart::File { .. } => None,
        })
        .map(|rel| root.join(rel))
        .collect()
}

/// The workspace's stream rules, compiled. A rule whose pattern no longer
/// compiles is skipped rather than taking the session down — that policy lives
/// in `harness_agent::rules::compile_all`, shared with the CLI.
fn stream_rules(workspace_root: &Path) -> harness_agent::rules::RuleSet {
    let specs = harness_runtime::rules::load(workspace_root);
    let (rules, skipped) = harness_agent::rules::compile_all(specs.iter().map(|s| s.parts()));
    for note in skipped {
        eprintln!("skipping stream rule {note}");
    }
    rules
}

/// The `app_meta` key holding the all-time tokens saved by context compression.
const TOTAL_TOKENS_SAVED_KEY: &str = "total_tokens_saved";

pub(crate) const STREAM_BATCH_BYTES: usize = 512;

/// A pending run older than this flushes on the next push even below the byte
/// threshold, so a slow stream (a local model, a fleet lane trickling tokens)
/// still updates at a human cadence instead of stalling until a full batch
/// accrues.
pub(crate) const STREAM_BATCH_MAX_AGE: std::time::Duration = std::time::Duration::from_millis(150);

/// Builds a client for a model id. Defaults to the shared runtime resolution
/// (saved connection settings / env / CLI login); tests and special hosts
/// inject their own.
pub type ClientFactory = Arc<dyn Fn(&str) -> Result<OxenClient, String> + Send + Sync>;

/// Builds a per-session host surface (a preview sink or lens).
pub type SurfaceFactory<T> = Box<dyn Fn(&str) -> Arc<T> + Send + Sync>;
/// Notifies the host about a session-scoped moment (e.g. deletion).
pub type SessionNotify = Box<dyn Fn(&str) + Send + Sync>;

/// Host-specific extension points beyond the [`EventSink`]. Every hook has a
/// protocol-stream default, so a headless host configures nothing; the
/// desktop overrides the preview pair with its native webview surfaces.
#[derive(Default)]
pub struct HostHooks {
    /// Per-session dev-server lifecycle sink. Default: statuses become
    /// `preview.status` protocol events.
    pub preview_sink: Option<SurfaceFactory<dyn harness_preview::PreviewSink>>,
    /// Per-session preview lens (`preview_screenshot` / `preview_console`).
    /// Default: no screenshots, empty console.
    pub preview_lens: Option<SurfaceFactory<dyn harness_preview::PreviewLens>>,
    /// Called after a session is deleted (the desktop closes its preview
    /// webview). Default: nothing.
    pub on_session_deleted: Option<SessionNotify>,
}

/// Batches streamed text tokens, tool-call argument deltas, *and* a running
/// tool's live output chunks so the transport isn't flooded with one event
/// per SSE delta (or per line of shell output) — a single large
/// `write_file` call streams thousands of argument fragments, and emitting
/// each one is enough to freeze a webview client. A run of same-kind events
/// coalesces until [`STREAM_BATCH_BYTES`] or [`STREAM_BATCH_MAX_AGE`]; a kind
/// switch (or any other event, via [`StreamBatch::flush`]) flushes first so
/// ordering on the wire stays exact; turn end flushes the tail.
#[derive(Clone)]
struct StreamBatch {
    sink: Arc<dyn EventSink>,
    session: String,
    pending: Arc<StdMutex<Pending>>,
}

/// The current same-kind run of stream content awaiting a flush, stamped with
/// when the run started so slow streams flush by age.
enum Pending {
    None,
    Text {
        buf: String,
        since: std::time::Instant,
    },
    ToolArgs {
        name: String,
        args: String,
        since: std::time::Instant,
    },
    /// Live output of one running tool call (a shell command's stdout as it
    /// streams). Chunks of the same call coalesce; a chunk from another call
    /// displaces the run, so per-call attribution on the wire stays exact.
    ToolProgress {
        call_id: String,
        name: String,
        chunk: String,
        since: std::time::Instant,
    },
}

impl Pending {
    fn text(t: &str) -> Self {
        Pending::Text {
            buf: t.to_string(),
            since: std::time::Instant::now(),
        }
    }

    fn tool_args(name: &str, delta: &str) -> Self {
        Pending::ToolArgs {
            name: name.to_string(),
            args: delta.to_string(),
            since: std::time::Instant::now(),
        }
    }

    fn tool_progress(call_id: &str, name: &str, chunk: &str) -> Self {
        Pending::ToolProgress {
            call_id: call_id.to_string(),
            name: name.to_string(),
            chunk: chunk.to_string(),
            since: std::time::Instant::now(),
        }
    }

    /// Whether the run is full or has been building long enough to ship.
    fn ripe(&self) -> bool {
        let (len, since) = match self {
            Pending::None => return false,
            Pending::Text { buf, since } => (buf.len(), since),
            Pending::ToolArgs { args, since, .. } => (args.len(), since),
            Pending::ToolProgress { chunk, since, .. } => (chunk.len(), since),
        };
        len >= STREAM_BATCH_BYTES || since.elapsed() >= STREAM_BATCH_MAX_AGE
    }
}

impl StreamBatch {
    fn new(sink: Arc<dyn EventSink>, session: String) -> Self {
        Self {
            sink,
            session,
            pending: Arc::new(StdMutex::new(Pending::None)),
        }
    }

    /// Absorb a batchable event (a token or tool-arg delta), coalescing it into
    /// the pending run. Returns `false` for any other event — the caller must
    /// [`flush`](Self::flush) and forward it itself.
    fn absorb(&self, event: &AgentEvent) -> bool {
        let (displaced, ready) = {
            let mut pending = self.pending.lock().expect("stream batch poisoned");
            // Extend a same-kind run in place; a kind (or tool) switch displaces
            // the prior run, which must be emitted before the new content.
            let displaced = match (event, &mut *pending) {
                (AgentEvent::Token(t), Pending::Text { buf, .. }) => {
                    buf.push_str(t);
                    None
                }
                (AgentEvent::Token(t), prior) => Some(std::mem::replace(prior, Pending::text(t))),
                (
                    AgentEvent::ToolDelta { name, delta, .. },
                    Pending::ToolArgs {
                        name: pending_name,
                        args,
                        ..
                    },
                ) if name == pending_name => {
                    args.push_str(delta);
                    None
                }
                (AgentEvent::ToolDelta { name, delta, .. }, prior) => {
                    Some(std::mem::replace(prior, Pending::tool_args(name, delta)))
                }
                (
                    AgentEvent::ToolProgress { call_id, chunk, .. },
                    Pending::ToolProgress {
                        call_id: pending_call,
                        chunk: pending_chunk,
                        ..
                    },
                ) if call_id == pending_call => {
                    pending_chunk.push_str(chunk);
                    None
                }
                (
                    AgentEvent::ToolProgress {
                        call_id,
                        name,
                        chunk,
                    },
                    prior,
                ) => Some(std::mem::replace(
                    prior,
                    Pending::tool_progress(call_id, name, chunk),
                )),
                _ => return false,
            };
            let ready = pending
                .ripe()
                .then(|| std::mem::replace(&mut *pending, Pending::None));
            (displaced, ready)
        };
        for run in [displaced, ready].into_iter().flatten() {
            self.emit(run);
        }
        true
    }

    fn flush(&self) {
        let pending = std::mem::replace(
            &mut *self.pending.lock().expect("stream batch poisoned"),
            Pending::None,
        );
        self.emit(pending);
    }

    fn emit(&self, run: Pending) {
        let event = match run {
            Pending::None => return,
            Pending::Text { buf, .. } => ProtocolEvent::Token {
                session: self.session.clone(),
                token: buf,
            },
            Pending::ToolArgs { name, args, .. } => ProtocolEvent::ToolDelta {
                session: self.session.clone(),
                name,
                delta: args,
            },
            Pending::ToolProgress {
                call_id,
                name,
                chunk,
                ..
            } => ProtocolEvent::ToolProgress {
                session: self.session.clone(),
                call_id,
                name,
                chunk,
            },
        };
        self.sink.emit(event);
    }
}

/// Whether a turn starts fresh (pushing a new user message) or retries the
/// existing transcript's trailing user turn (e.g. after authenticating past a
/// 401). Both drive the identical streaming/accounting scaffold in
/// [`SessionService::execute_turn`].
enum TurnKind {
    Fresh {
        prompt: String,
        attachments: Vec<Attachment>,
    },
    Retry,
    /// Start from background results that landed while the chat was idle.
    Deliver,
}

/// A message whose turn failed before it could start (its model couldn't be
/// reached or loaded), so it is in no transcript yet.
pub struct UnsentTurn {
    prompt: String,
    attachments: Vec<Attachment>,
}

/// Whether a session's row names a local model that can still be run: it was
/// recorded as local (or predates the `mode` column and ran against a
/// loopback `llama-server`), its weights are on disk, and the runtime is
/// installed.
fn recorded_local(meta: &SessionMeta) -> Result<bool, String> {
    if llama_server_path().is_none() {
        return Ok(false);
    }
    // A chat on a model installed here runs locally however it was
    // recorded: CLI sessions record the catalog id and no mode, and one
    // started with `--model <local>` recorded the hub's URL — where the
    // name only earns a 404. Cloud ids never resolve as installed models.
    Ok(installed_local_id(&meta.model).is_ok())
}

/// Lock a chat's agent for a settings change. A turn holds the agent for its
/// whole run, so this refuses rather than hang the caller until the reply
/// finishes.
pub(crate) fn lock_between_turns(
    arc: &Arc<Mutex<Agent>>,
) -> Result<tokio::sync::MutexGuard<'_, Agent>, String> {
    arc.try_lock()
        .map_err(|_| "finish the current turn to switch models".to_string())
}

/// The service tier a chat recorded for `model`, if the catalog still offers
/// it there. A tier the model no longer lists (or a chat that fell back to
/// another model) runs on the default rather than on a tier nobody prices.
fn saved_service_tier(
    store: &HistoryStore,
    session: &str,
    model: &str,
) -> Result<Option<String>, String> {
    let saved: Option<String> = store
        .session_state(session, SERVICE_TIER_STATE)
        .map_err(|e| format!("reading the service tier of session {session}: {e}"))?;
    Ok(saved.filter(|tier| harness_local::limits::service_tiers(model).contains(tier)))
}

/// Session-scoped choices for a client that owns its model preferences and tools.
pub struct ExternalClient {
    pub questions: bool,
    pub servers: Vec<harness_tools::mcp::Connected>,
}

/// The outer request may include multiple automatic stages.
pub struct RunResult {
    pub text: String,
    pub stop: Option<RunStop>,
}

#[derive(Clone, Copy)]
pub enum RunStop {
    OutputLimit,
    Guard(harness_agent::TurnStop),
}

/// Configures and builds a [`SessionService`].
pub struct SessionServiceBuilder {
    sink: Arc<dyn EventSink>,
    features: harness_config::features::FeatureFlags,
    cloud_model: Option<String>,
    active_project: Option<PathBuf>,
    store: Option<Arc<HistoryStore>>,
    client_factory: Option<ClientFactory>,
    hooks: HostHooks,
    external: Option<ExternalClient>,
}

impl SessionServiceBuilder {
    /// Override the startup feature flags (default: process environment).
    pub fn feature_flags(mut self, features: harness_config::features::FeatureFlags) -> Self {
        self.features = features;
        self
    }

    /// The cloud model new sessions start on. Default: the persisted selection.
    pub fn cloud_model(mut self, model: impl Into<String>) -> Self {
        self.cloud_model = Some(model.into());
        self
    }

    /// The active project directory new chats are rooted in. Default: the
    /// launch directory (resolved lazily).
    pub fn active_project(mut self, root: impl Into<PathBuf>) -> Self {
        self.active_project = Some(root.into());
        self
    }

    /// The history store. Default: the shared on-disk database at
    /// `harness_config::paths::history_db()`.
    pub fn store(mut self, store: Arc<HistoryStore>) -> Self {
        self.store = Some(store);
        self
    }

    /// How clients are built for a model id. Default: the shared runtime
    /// resolution (saved connection settings / env / CLI login).
    pub fn client_factory(
        mut self,
        factory: impl Fn(&str) -> Result<OxenClient, String> + Send + Sync + 'static,
    ) -> Self {
        self.client_factory = Some(Arc::new(factory));
        self
    }

    /// Host-specific extension points (native preview surfaces, …).
    pub fn hooks(mut self, hooks: HostHooks) -> Self {
        self.hooks = hooks;
        self
    }

    /// Run one externally owned chat without writing global model defaults.
    pub fn external_client(mut self, client: ExternalClient) -> Self {
        self.external = Some(client);
        self
    }

    pub fn build(self) -> SessionService {
        SessionService {
            sink: self.sink,
            features: self.features,
            store: self
                .store
                .map(Ok)
                .unwrap_or_else(|| open_history_store().map(Arc::new)),
            cloud_model: Mutex::new(
                self.cloud_model
                    .unwrap_or_else(harness_runtime::models::selected),
            ),
            active_project: Mutex::new(self.active_project.unwrap_or_default()),
            client_factory: self.client_factory.unwrap_or_else(|| {
                Arc::new(|model| {
                    harness_runtime::connection::build_client(model).map_err(|e| e.to_string())
                })
            }),
            hooks: self.hooks,
            external: self.external,
            agents: Mutex::new(HashMap::new()),
            current: Mutex::new(None),
            // New chats start on the model the user last used, local ones
            // included — but a local model is only a *name* here: no server
            // starts until a chat on it is sent to (`ready_agent`), so
            // launching never commits a model's worth of memory.
            local_server: Arc::new(Mutex::new(None)),
            local_model: Mutex::new(remembered_local_model()),
            pending_questions: PendingQuestions::default(),
            pending_approvals: PendingApprovals::default(),
            cancels: Mutex::new(HashMap::new()),
            interjections: Mutex::new(HashMap::new()),
            unsent: Mutex::new(HashMap::new()),
            fleet_spawners: StdMutex::new(HashMap::new()),
            fleet_cancels: Default::default(),
            session_tasks: StdMutex::new(HashMap::new()),
            session_asides: StdMutex::new(HashMap::new()),
            dev_servers: harness_preview::DevServerManager::new(),
            crash_announced: StdMutex::new(HashMap::new()),
            session_refs: StdMutex::new(HashMap::new()),
            media_libraries: StdMutex::new(HashMap::new()),
            workbenches: StdMutex::new(HashMap::new()),
        }
    }
}

/// A directory entry for a model that can't be called right now.
fn unreachable_model(reason: String) -> harness_agent::ModelEndpoint {
    harness_agent::ModelEndpoint {
        client: None,
        context_window: None,
        max_output_tokens: None,
        accepts_images: None,
        unavailable: Some(reason),
    }
}

/// Open the shared on-disk history store (the same DB the agents persist to).
fn open_history_store() -> Result<HistoryStore, String> {
    let path = harness_config::paths::history_db().map_err(|e| e.to_string())?;
    HistoryStore::open(path).map_err(|e| e.to_string())
}

/// The directory the process was launched from — the default/initial project.
pub fn launch_dir() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// The transport-agnostic host: per-session agents, each behind its own lock
/// so turns in different chats run concurrently. Fields are public — this is
/// a host-integration layer, and front ends (the Tauri app, the HTTP server)
/// legitimately reach the managers and pending maps directly.
pub struct SessionService {
    pub sink: Arc<dyn EventSink>,
    features: harness_config::features::FeatureFlags,
    /// The history store every agent persists to. `Err` when the on-disk
    /// database couldn't open (checked at first use so construction is
    /// infallible, mirroring how hosts always open a window/socket first).
    store: Result<Arc<HistoryStore>, String>,
    /// Builds clients for model ids.
    pub client_factory: ClientFactory,
    pub(crate) workbenches: StdMutex<HashMap<String, Arc<crate::workbench::Workbench>>>,
    /// Host-specific extension points.
    pub hooks: HostHooks,
    pub(crate) external: Option<ExternalClient>,
    /// Per-session agents — a cache, never the source of truth.
    pub agents: Mutex<HashMap<String, Arc<Mutex<Agent>>>>,
    /// The session the host currently shows.
    pub current: Mutex<Option<String>>,
    /// The one local `llama-server`, kept alive while new chats start on its
    /// model or a chat held in memory is on it.
    pub local_server: Arc<Mutex<Option<LocalServer>>>,
    /// The local model new sessions start on, instead of the cloud one.
    pub local_model: Mutex<Option<String>>,
    /// The cloud model new sessions start on when no local model is active.
    /// A chat's own model lives on its session row, not here.
    pub cloud_model: Mutex<String>,
    /// The active project's directory — new chats are rooted here. Empty
    /// means "the launch directory" (resolved lazily by [`Self::active_root`]).
    pub active_project: Mutex<PathBuf>,
    /// Questions the agent is currently waiting on the client to answer.
    pub pending_questions: PendingQuestions,
    /// Permission approvals the agent is currently waiting on the client for.
    pub pending_approvals: PendingApprovals,
    /// Stop signals for in-flight turns, keyed by session. Held here (not on
    /// the agent) so [`Self::cancel_turn`] can fire one without taking the
    /// agent's lock, which the running turn holds for its whole duration.
    pub cancels: Mutex<HashMap<String, CancellationToken>>,
    /// Mid-turn steering channels for in-flight turns, keyed by session —
    /// same lifecycle (and same reason to live here) as `cancels`. See
    /// [`Self::interject`].
    pub interjections: Mutex<HashMap<String, harness_agent::Interjections>>,
    /// The message each chat's last turn failed to start with, keyed by
    /// session. A retry sends it; a new message records it first, so the
    /// model still sees what the user said. In memory only: it does not
    /// outlive the process.
    pub unsent: Mutex<HashMap<String, UnsentTurn>>,
    /// Each session agent's `spawn_agents` spawner, so a turn can hand it the
    /// turn's stop signal. Std mutex: touched briefly, from sync builders too.
    pub fleet_spawners: StdMutex<HashMap<String, Arc<harness_agent::FleetSpawner>>>,
    /// The stop signal of every fleet in flight, by (session, fleet id), so a
    /// client can stop one fleet without ending the turn around it (see
    /// [`Self::cancel_fleet`]). Registered by each session's `HostFleetSink`.
    fleet_cancels: crate::bridges::FleetCancels,
    /// Each session's background-task registry, so a client can list and
    /// kill tasks without the agent lock a running turn holds (see
    /// [`Self::list_tasks`]). Mirrors `agents`; evicted in lockstep.
    session_tasks: StdMutex<HashMap<String, Arc<harness_tools::tasks::BackgroundTasks>>>,
    /// Each session's aside queue (results that finish on their own — a
    /// `wait: false` fleet's report), kept across agent rebuilds. A resumed
    /// or model-switched session gets a fresh registry, and a background
    /// fleet started on the old one keeps pushing into the queue it was
    /// built with; sharing the queue per session is what lets that report
    /// still reach the model.
    session_asides: StdMutex<HashMap<String, harness_tools::Asides>>,
    /// Dev servers the agent started for live preview, at most one per
    /// session. NOT evicted with the agents map — a background chat's server
    /// keeps serving until stopped or the host exits.
    pub dev_servers: harness_preview::DevServerManager,
    /// Each session's staged reference media (`[Image #N]` labels → files),
    /// kept across agent rebuilds like the aside queue: a label handed out
    /// on turn one must still resolve on turn ten.
    session_refs: StdMutex<HashMap<String, Arc<harness_media::MediaRefs>>>,
    /// One media library per project root, shared by every chat in that
    /// project; its change feed is forwarded once per library.
    media_libraries: StdMutex<HashMap<PathBuf, Arc<harness_media::MediaLibrary>>>,
    /// Sessions already told (once) that their dev server died.
    crash_announced: StdMutex<HashMap<String, String>>,
}

/// The store id of an installed local model named by its store id or its
/// catalog id (`gemma-4-26b-a4b-q3` → `gemma-4-26b-a4b-it-gguf-q3-k-m`), the
/// same offline-first resolution the CLI's `--local` uses; a model that
/// isn't on disk says so instead of failing deeper in.
pub(crate) fn installed_local_id(id: &str) -> Result<String, String> {
    let store = ModelStore::open().map_err(|e| e.to_string())?;
    match harness_local::resolve_runnable(&store, id) {
        Ok(harness_local::Runnable::Installed { model, .. }) => Ok(model.id),
        Ok(harness_local::Runnable::Downloadable { .. }) => Err(format!(
            "{id} isn't downloaded yet; download it in Settings → Local models"
        )),
        Err(e) => Err(e.to_string()),
    }
}

/// The local model the user last used, if it is still installed here — the
/// launch-time default for new chats. A model since deleted (or a runtime
/// since removed) is forgotten in favour of the cloud default.
fn remembered_local_model() -> Option<String> {
    let id = harness_runtime::models::active_local()?;
    llama_server_path()?;
    installed_local_id(&id).ok()
}

/// How a local model's server would be started on this machine. Its context
/// is what a dormant chat reports before its server is up.
fn planned_local_load(store: &ModelStore, id: &str) -> fit::LoadPlan {
    store.load_plan(id, harness_local::detect_hardware().usable_budget)
}

/// The address a dormant local chat is built on before its server starts.
/// Nothing listens there: [`SessionService::ready_agent`] swaps in the live
/// server's address before the chat's first model call.
const DORMANT_LOCAL_URL: &str = "http://127.0.0.1:0/v1";

impl SessionService {
    pub fn builder(sink: Arc<dyn EventSink>) -> SessionServiceBuilder {
        SessionServiceBuilder {
            sink,
            features: harness_config::features::FeatureFlags::from_env(),
            cloud_model: None,
            active_project: None,
            store: None,
            client_factory: None,
            hooks: HostHooks::default(),
            external: None,
        }
    }

    /// The history store, or why it couldn't open.
    pub fn store(&self) -> Result<Arc<HistoryStore>, String> {
        self.store.clone()
    }

    pub fn feature_flags(&self) -> harness_config::features::FeatureFlags {
        self.features
    }

    // --- Client & model selection -------------------------------------------

    /// The client, model label, and context window for a new agent: the
    /// model the user last used (see `remember_last_model`), local or
    /// cloud.
    ///
    /// A local default never loads here — opening a chat is not asking for a
    /// model. The chat rides the running server if it is already serving
    /// that model, else it is built dormant and its server starts when the
    /// chat is first sent to.
    pub async fn client_for(&self) -> Result<(OxenClient, String, Option<usize>), String> {
        let local_id = self.local_model.lock().await.clone();
        if let Some(id) = local_id {
            match self.local_client(&id).await {
                Ok(found) => return Ok(found),
                // Deleted since it became the default (or the runtime went):
                // stop defaulting to it, and fall back to the cloud model.
                Err(_) => *self.local_model.lock().await = None,
            }
        }
        let model = self.cloud_model.lock().await.clone();
        // The catalog-reported context window when a fetch has cached it;
        // `None` falls back to the name-derived table in `harness-agent`.
        let context_window = harness_local::limits::context_window(&model);
        Ok(((self.client_factory)(&model)?, model, context_window))
    }

    /// [`Self::client_for`], ready to call right now: a one-shot side task
    /// the user asked for (generating a theme) starts a local default's
    /// server instead of getting a dormant client.
    pub async fn ready_default_client(
        &self,
    ) -> Result<(OxenClient, String, Option<usize>), String> {
        let (client, model, context) = self.client_for().await?;
        if client.base_url() != DORMANT_LOCAL_URL {
            return Ok((client, model, context));
        }
        let (base_url, context) = self.ensure_local_server(&model).await?;
        Ok((
            OxenClient::new(base_url, "local", &model),
            model,
            Some(context),
        ))
    }

    /// A client for local model `id` without loading it: the running server
    /// when it serves `id`, else a dormant client [`Self::ready_agent`] wakes
    /// on the chat's first send, reporting the window it will be started with.
    pub(crate) async fn local_client(
        &self,
        id: &str,
    ) -> Result<(OxenClient, String, Option<usize>), String> {
        let id = installed_local_id(id)?;
        if llama_server_path().is_none() {
            return Err(format!(
                "the local runtime isn't installed. {}",
                harness_local::install_hint()
            ));
        }
        if let Some((base_url, ctx)) = self.live_local_server(&id).await {
            return Ok((OxenClient::new(base_url, "local", &id), id, Some(ctx)));
        }
        let store = ModelStore::open().map_err(|e| e.to_string())?;
        let context = planned_local_load(&store, &id).context as usize;
        Ok((
            OxenClient::new(DORMANT_LOCAL_URL, "local", &id),
            id,
            Some(context),
        ))
    }

    /// Make `model` what new chats start on — the model the user just chose
    /// or sent a message with — here and in `models.json`, so the next
    /// launch starts there too. A local model is remembered by name only;
    /// nothing is loaded. Moving the default off a local model lets its
    /// server go once no chat in memory needs it.
    ///
    /// The choice is persisted only when it changes. A failed write keeps the
    /// default for this run and says so in the chat rather than failing the
    /// turn or switch that prompted it.
    async fn remember_last_model(&self, session: &str, model: &str, local: bool) {
        if self.external.is_some() {
            return;
        }
        let changed = if local {
            let mut current = self.local_model.lock().await;
            let changed = current.as_deref() != Some(model);
            *current = Some(model.to_string());
            changed
        } else {
            let was_local = self.local_model.lock().await.take().is_some();
            let mut cloud = self.cloud_model.lock().await;
            let changed = was_local || *cloud != model;
            *cloud = model.to_string();
            changed
        };
        if !changed {
            return;
        }
        let saved = if local {
            harness_runtime::models::set_active_local(model)
        } else {
            // Selecting a cloud model also clears the remembered local one.
            harness_runtime::models::set_selected(model)
        };
        if let Err(e) = saved {
            self.sink.emit(ProtocolEvent::Notice {
                session: session.to_string(),
                kind: "default_model_unsaved".into(),
                text: format!(
                    "New chats will use {model} until the app restarts — saving it as the \
                     default failed: {e}"
                ),
            });
        }
        if !local {
            self.drop_idle_local_server().await;
        }
    }

    /// Ensure a `llama-server` is running for local model `id`, returning its
    /// base URL and context size. Reuses the running server only when it is
    /// alive *and* serving this model; a dead process (crashed, or reclaimed
    /// under memory pressure) or one serving a different model is dropped —
    /// freeing its memory before the new load — and replaced, streaming
    /// `local.status` load phases.
    pub async fn ensure_local_server(&self, id: &str) -> Result<(String, usize), String> {
        // Chats record either id form; the running server answers to one.
        let id = &installed_local_id(id)?;
        let mut guard = self.local_server.lock().await;
        if let Some(s) = guard.as_mut() {
            if s.model_id() == id && s.is_alive() {
                return Ok((s.base_url().to_string(), s.context_size() as usize));
            }
            // The memory guard stopped it: say why once instead of quietly
            // reloading into the same squeeze. Sending again retries.
            if s.model_id() == id {
                if let Some(reason) = s.memory_trip() {
                    *guard = None;
                    return Err(reason);
                }
            }
            // Replacing a live server kills it under whatever is streaming
            // from it, so a model that is mid-reply in some chat keeps it.
            if s.is_alive() {
                let serving = s.model_id().to_string();
                if self.mid_turn_on(&serving).await? {
                    return Err(format!(
                        "{serving} is mid-reply in another chat, and only one local model \
                         runs at a time — wait for it to finish, or pick a cloud model here"
                    ));
                }
            }
            // Drop (and kill) the stale server *before* starting the new one:
            // two resident models can exceed the machine's memory.
            *guard = None;
        }
        if llama_server_path().is_none() {
            return Err("the local runtime isn't installed".to_string());
        }
        let store = ModelStore::open().map_err(|e| e.to_string())?;
        if !store.is_installed(id) {
            return Err(format!("{id} isn't downloaded"));
        }
        let plan = planned_local_load(&store, id);
        // Warnings reach the user as `memory.notice`; a refusal is this
        // send's error.
        if let harness_local::memory::LoadAdvice::Refuse(why) = harness_local::memory::preflight(
            id,
            plan.footprint_bytes,
            harness_local::memory::Residency::Resident,
        ) {
            return Err(why);
        }
        let sink = self.sink.clone();
        let model = id.to_string();
        let server =
            LocalServer::start_with_context(&store.path_for(id), id, plan.context, move |phase| {
                sink.emit(ProtocolEvent::LocalStatus {
                    model: model.clone(),
                    phase: translate::local_phase(phase),
                });
            })
            .await
            .map_err(|e| e.to_string())?;
        let result = (
            server.base_url().to_string(),
            server.context_size() as usize,
        );
        *guard = Some(server);
        Ok(result)
    }

    /// Whether a turn is in flight in any chat recorded on `model`.
    async fn mid_turn_on(&self, model: &str) -> Result<bool, String> {
        let running: Vec<String> = self.cancels.lock().await.keys().cloned().collect();
        let store = self.store()?;
        for id in running {
            match store.session_meta(&id) {
                Ok(meta) if meta.model == model => return Ok(true),
                Ok(_) | Err(HistoryError::SessionNotFound(_)) => {}
                Err(e) => return Err(format!("reading session {id}: {e}")),
            }
        }
        Ok(false)
    }

    /// The client, model label, and context window for rebuilding an
    /// *existing* session: the model that chat was last on, not whichever one
    /// another chat picked since — each chat owns its model.
    ///
    /// A cloud model is honored when it was recorded against the endpoint we
    /// are configured for. A local model is honored when it is still
    /// installed; if its server isn't up the agent is built *dormant*, on
    /// the dead address the row remembers, and [`Self::ready_agent`]
    /// starts the server when the chat is next sent to — opening a chat
    /// never loads a model. Anything else (a transcript imported from
    /// another tool, a chat from a since-changed connection, a local model
    /// since deleted) falls back to the default for new chats, since its
    /// model id means nothing here; the first turn says so.
    async fn client_for_session(
        &self,
        session: &str,
    ) -> Result<(OxenClient, String, Option<usize>), String> {
        let meta = self
            .store()?
            .session_meta(session)
            .map_err(|e| format!("reading session {session}: {e}"))?;
        if meta.model.is_empty() {
            return self.client_for().await;
        }
        // Installed-here wins over how the row was recorded (see
        // `recorded_local`): a local model's name sent to the hub 404s.
        let local = recorded_local(&meta)?;
        if !local && meta.mode != MODE_LOCAL {
            let client = (self.client_factory)(&meta.model)?;
            if client.base_url() == meta.base_url {
                let context_window = harness_local::limits::context_window(&meta.model);
                return Ok((client, meta.model, context_window));
            }
        }
        if local {
            let (base_url, context_window) = match self.live_local_server(&meta.model).await {
                Some((base_url, ctx)) => (base_url, Some(ctx)),
                None => (
                    meta.base_url,
                    meta.context_window.and_then(|w| usize::try_from(w).ok()),
                ),
            };
            let client = OxenClient::new(base_url, "local", &meta.model);
            return Ok((client, meta.model, context_window));
        }
        self.client_for().await
    }

    /// The running local server's base URL and context size, if it is alive
    /// and serving `id`.
    async fn live_local_server(&self, id: &str) -> Option<(String, usize)> {
        // Rows may hold the catalog id; the server answers to the store id.
        let id = &installed_local_id(id).ok()?;
        let mut guard = self.local_server.lock().await;
        let server = guard.as_mut()?;
        (server.model_id() == id && server.is_alive()).then(|| {
            (
                server.base_url().to_string(),
                server.context_size() as usize,
            )
        })
    }

    /// [`MODE_LOCAL`] when `model` is the local model new chats start on,
    /// else [`MODE_CLOUD`].
    async fn mode_of(&self, model: &str) -> &'static str {
        if self.local_model.lock().await.as_deref() == Some(model) {
            MODE_LOCAL
        } else {
            MODE_CLOUD
        }
    }

    /// Stop defaulting new chats to a local model, and shut its server down
    /// unless a chat held in memory is still on it.
    pub async fn release_local_model(&self) {
        *self.local_model.lock().await = None;
        self.drop_idle_local_server().await;
    }

    /// Shut the local server down once nothing needs it: its model isn't the
    /// one new chats start on, and no chat held in memory (the one in view,
    /// or any mid-turn) is recorded on that model. Its weights are gigabytes of
    /// memory, and a chat that comes back to it restarts it on its next turn.
    ///
    /// If a chat's row can't be read the server is kept: wrongly keeping it
    /// costs memory, wrongly killing it fails a reply mid-stream.
    async fn drop_idle_local_server(&self) {
        let default = self.local_model.lock().await.clone();
        let held: Vec<String> = self.agents.lock().await.keys().cloned().collect();
        let Ok(store) = self.store() else {
            return;
        };
        let mut guard = self.local_server.lock().await;
        let Some(serving) = guard.as_ref().map(|s| s.model_id().to_string()) else {
            return;
        };
        if default.as_deref() == Some(serving.as_str()) {
            return;
        }
        for id in held {
            match store.session_meta(&id) {
                Ok(meta) if meta.model == serving => return,
                Ok(_) | Err(HistoryError::SessionNotFound(_)) => {}
                Err(_) => return,
            }
        }
        *guard = None;
    }

    /// Switch the chat in view to a cloud `model` — see
    /// [`Self::set_session_model`].
    pub async fn set_model(&self, model: &str) -> Result<SessionInfo, String> {
        self.current_agent().await?;
        let session = { self.current.lock().await.clone() }
            .ok_or_else(|| "no current session".to_string())?;
        self.set_session_model(&session, model).await
    }

    /// Switch one chat to a cloud `model`, continuing the same conversation:
    /// the transcript stays, only the model (and, if coming from a local
    /// model, the client) is swapped. The choice is recorded on the session,
    /// so that chat comes back on it; other chats keep their own models. As
    /// the model the user last chose, it is also what new chats start on.
    pub async fn set_session_model(
        &self,
        session: &str,
        model: &str,
    ) -> Result<SessionInfo, String> {
        let model = model.trim();
        if model.is_empty() {
            return Err("model id cannot be empty".into());
        }
        let arc = self.agent_or_build(session).await?;
        let mut agent = lock_between_turns(&arc)?;
        // Build the client first: a pick that fails must leave the chat as
        // it was, combo included. Then picking one model is choosing to
        // leave the combo.
        let client = (self.client_factory)(model)?;
        self.forget_combo(&mut agent)?;
        // An explicit model pick is the user's latest choice for new chats
        // too, whether or not this chat was the one on a combo.
        self.remember_combo(session, None);
        // The new model's catalog-reported window, when cached; `None` falls
        // back to the name-derived one.
        let context_window = harness_local::limits::context_window(model);
        self.move_agent(&mut agent, client, model, MODE_CLOUD, context_window)?;
        let info = self.info_for(&agent);
        drop(agent);
        self.remember_last_model(session, model, false).await;
        // This chat may have been the last one on the local server.
        self.drop_idle_local_server().await;
        Ok(info)
    }

    /// Switch one chat to a downloaded local model, continuing the same
    /// conversation — the local counterpart of [`Self::set_session_model`],
    /// and likewise the model new chats now start on. Nothing loads yet: the
    /// chat rides the running server if it already serves this model, else
    /// its server starts when the chat is next sent to. Unlike
    /// [`Self::use_local_model`] it opens no new chat.
    pub async fn set_session_local_model(
        &self,
        session: &str,
        id: &str,
    ) -> Result<SessionInfo, String> {
        let (client, id, context) = self.local_client(id).await?;
        let arc = self.agent_or_build(session).await?;
        let mut agent = lock_between_turns(&arc)?;
        self.forget_combo(&mut agent)?;
        self.remember_combo(session, None);
        self.move_agent(&mut agent, client, &id, MODE_LOCAL, context)?;
        let info = self.info_for(&agent);
        drop(agent);
        self.remember_last_model(session, &id, true).await;
        // This chat may have been the last one on another local model.
        self.drop_idle_local_server().await;
        Ok(info)
    }

    /// Point a chat's agent at `model` on `client`, recording the move on its
    /// session row first so the row a cold resume rebuilds from never lags
    /// the live agent.
    pub(crate) fn move_agent(
        &self,
        agent: &mut Agent,
        client: OxenClient,
        model: &str,
        mode: &str,
        context_window: Option<usize>,
    ) -> Result<(), String> {
        let session = agent.session_id().to_string();
        let store = self.store()?;
        // A tier is priced per model: the next model starts on its default.
        if agent.model() != model {
            store
                .clear_session_state(&session, SERVICE_TIER_STATE)
                .map_err(|e| format!("clearing the service tier of session {session}: {e}"))?;
            agent.set_service_tier(None);
        }
        store
            .set_session_model(
                &session,
                &SessionEndpoint {
                    model,
                    base_url: client.base_url(),
                    mode,
                    context_window: context_window.map(|w| w as i64),
                },
            )
            .map_err(|e| format!("recording {model} on session {session}: {e}"))?;
        agent.set_client(client);
        agent.set_model(model);
        // `None` limits fall back to the name-derived window and the
        // configured reply reserve.
        agent.set_context_window(context_window);
        agent.set_max_output_tokens(harness_local::limits::max_output_tokens(model));
        agent.set_accepts_images(harness_local::limits::accepts_images(model));
        // Follow the move through to the fleet spawner so a later
        // spawn_agents fleet runs on the new model, endpoint and limits.
        if let Some(spawner) = self.fleet_spawner_for(&session) {
            spawner.follow(agent);
        }
        Ok(())
    }

    /// Bring a chat's agent in line with where its model calls must go, right
    /// before it makes any (a turn, a code review, a lane follow-up) — the
    /// things that are deliberately not done when a chat is merely opened:
    ///
    /// - a local-model chat gets its server started (or restarted, if it
    ///   died or was shut down while the chat sat idle) — including one
    ///   built dormant on a local default, which loads nothing until here;
    /// - a chat rebuilt somewhere other than where its row says it ran — a
    ///   different model, or the same model id on a different endpoint —
    ///   says so, once, and its row is brought up to date;
    /// - the compression setting, which is global, reaches a chat that was
    ///   already in memory when it changed.
    async fn ready_agent(&self, session: &str, agent: &mut Agent) -> Result<(), String> {
        let meta = self
            .store()?
            .session_meta(session)
            .map_err(|e| format!("reading session {session}: {e}"))?;
        agent.set_compression_mode(harness_runtime::compression::mode());
        // A rebuilt agent comes back at its chat's stage, and in plan mode
        // if that is where it was left.
        self.restore_combo(session, agent)?;

        // Built dormant on a local default (a new chat, or one that fell
        // back to the default): this is the send that loads the model.
        if agent.base_url() == DORMANT_LOCAL_URL {
            let model = agent.model().to_string();
            let (base_url, context) = self.ensure_local_server(&model).await?;
            let client = OxenClient::new(base_url, "local", &model);
            self.move_agent(agent, client, &model, MODE_LOCAL, Some(context))?;
        }

        let same_model = agent.model() == meta.model;
        // A local chat's address changes with every server start; that is
        // this function's job to follow, not a move to announce.
        if same_model && recorded_local(&meta)? {
            let on_live_server = match self.live_local_server(&meta.model).await {
                Some((base_url, _)) => agent.base_url() == base_url,
                None => false,
            };
            if !on_live_server {
                let (base_url, context) = self.ensure_local_server(&meta.model).await?;
                let client = OxenClient::new(base_url, "local", &meta.model);
                self.move_agent(agent, client, &meta.model, MODE_LOCAL, Some(context))?;
            }
            return Ok(());
        }

        // An empty address means the row isn't ours to correct (a transcript
        // imported from another tool): it keeps what it was made with.
        if meta.model.is_empty() || meta.base_url.is_empty() {
            return Ok(());
        }
        if same_model && agent.base_url() == meta.base_url {
            return Ok(());
        }
        let model = agent.model().to_string();
        let text = if same_model {
            format!(
                "This chat last ran at {}, which isn't the current connection — \
                 it continues on {model} at {}.",
                meta.base_url,
                agent.base_url()
            )
        } else {
            format!(
                "{} can't be reached from here anymore — this chat continues on {model}.",
                meta.model
            )
        };
        self.sink.emit(ProtocolEvent::Notice {
            session: session.to_string(),
            kind: "model_unreachable".into(),
            text,
        });
        let endpoint = SessionEndpoint {
            model: &model,
            base_url: agent.base_url(),
            mode: self.mode_of(&model).await,
            context_window: Some(agent.context_window() as i64),
        };
        self.store()?
            .set_session_model(session, &endpoint)
            .map_err(|e| format!("recording {model} on session {session}: {e}"))
    }

    /// [`Self::ready_agent`] for a caller that doesn't hold the agent. A chat
    /// mid-turn was readied when that turn began, so it is left alone rather
    /// than waited on.
    pub(crate) async fn ready_if_idle(
        &self,
        session: &str,
        arc: &Arc<Mutex<Agent>>,
    ) -> Result<(), String> {
        match arc.try_lock() {
            Ok(mut agent) => self.ready_agent(session, &mut agent).await,
            Err(_) => Ok(()),
        }
    }

    // --- Agent assembly ------------------------------------------------------

    /// Shared agent dependencies — the tool registry (defaults + the question
    /// bridge, *before* user preferences) and the history store.
    /// [`Self::finish_tools`] completes the registry once the session id is
    /// known.
    fn agent_parts(
        &self,
        workspace_root: &Path,
        session: &str,
    ) -> Result<(ToolRegistry, Arc<HistoryStore>), String> {
        let workspace = Workspace::new(workspace_root).map_err(|e| e.to_string())?;
        let brave_key = harness_runtime::connection::brave_key_override();
        let mut tools = ToolRegistry::default_for_workspace_with_web_key(workspace, brave_key);
        if self.external.as_ref().is_none_or(|client| client.questions) {
            tools.register_typed(AskUserTool::new(Arc::new(HostAsker {
                sink: self.sink.clone(),
                session: session.to_string(),
                pending: self.pending_questions.clone(),
            })));
        }
        if let Some(client) = &self.external {
            for server in &client.servers {
                for tool in &server.tools {
                    if tools.get(tool.name()).is_some() {
                        return Err(format!("duplicate MCP tool name {}", tool.name()));
                    }
                    tools.register(tool.clone());
                }
            }
        }
        // The agent's view of how well the user knows this codebase (from
        // the study game), so it can pitch its explanations.
        tools.register_typed(harness_study::UnderstandingTool::new(workspace_root));
        tools.set_asides(self.asides_for(session, tools.asides()));
        if let Some(tasks) = tools.background_tasks().cloned() {
            self.watch_tasks(session, tasks);
        }
        Ok((tools, self.store()?))
    }

    /// Keep a session's task registry reachable for [`Self::list_tasks`] and
    /// forward every change as a `tasks.changed` event. The forwarder holds
    /// only a weak handle, so it ends with the registry.
    fn watch_tasks(&self, session: &str, tasks: Arc<harness_tools::tasks::BackgroundTasks>) {
        self.session_tasks
            .lock()
            .expect("session tasks poisoned")
            .insert(session.to_string(), tasks.clone());
        let mut changes = tasks.changes();
        let weak = Arc::downgrade(&tasks);
        let sink = self.sink.clone();
        let session = session.to_string();
        tokio::spawn(async move {
            while changes.changed().await.is_ok() {
                let Some(tasks) = weak.upgrade() else { break };
                let list = tasks.snapshot().await;
                sink.emit(ProtocolEvent::TasksChanged {
                    session: session.clone(),
                    tasks: list.into_iter().map(translate::task_summary).collect(),
                });
                if tasks.has_settled_unannounced().await {
                    sink.emit(ProtocolEvent::DeliveryReady {
                        session: session.clone(),
                    });
                }
            }
        });
    }

    /// The session's background shell tasks, running and ended, oldest first.
    pub async fn list_tasks(&self, session: &str) -> Vec<harness_protocol::TaskSummary> {
        let tasks = self
            .session_tasks
            .lock()
            .expect("session tasks poisoned")
            .get(session)
            .cloned();
        match tasks {
            Some(tasks) => tasks
                .snapshot()
                .await
                .into_iter()
                .map(translate::task_summary)
                .collect(),
            None => Vec::new(),
        }
    }

    /// Kill one of the session's background tasks (the whole process group).
    pub async fn kill_task(&self, session: &str, id: u64) -> Result<String, String> {
        let tasks = self
            .session_tasks
            .lock()
            .expect("session tasks poisoned")
            .get(session)
            .cloned()
            .ok_or_else(|| format!("no background tasks for session {session}"))?;
        tasks.kill(id).await.map_err(|e| e.to_string())
    }

    /// The session's aside queue, registering `fresh` as it on first sight —
    /// and, then, announcing every result that lands in it as
    /// `turn.delivery_ready`, so a client can deliver one that arrives while
    /// the chat is idle. The watcher ends with the queue.
    fn asides_for(&self, session: &str, fresh: harness_tools::Asides) -> harness_tools::Asides {
        let mut asides = self.session_asides.lock().expect("session asides poisoned");
        if let Some(existing) = asides.get(session) {
            return existing.clone();
        }
        let mut arrivals = fresh.arrivals();
        let sink = self.sink.clone();
        let sid = session.to_string();
        tokio::spawn(async move {
            while arrivals.changed().await.is_ok() {
                sink.emit(ProtocolEvent::DeliveryReady {
                    session: sid.clone(),
                });
            }
        });
        asides.insert(session.to_string(), fresh.clone());
        fresh
    }

    /// The session's reference-media registry, created on first sight. The
    /// registry lives in memory, so a chat reopened after a restart gets its
    /// chips back from the stored transcript; without that, "redo
    /// [Image #1]" fails even though the image is right there in the history.
    fn refs_for(&self, session: &str) -> Result<Arc<harness_media::MediaRefs>, String> {
        if let Some(existing) = self
            .session_refs
            .lock()
            .map_err(|_| "session refs poisoned".to_string())?
            .get(session)
        {
            return Ok(existing.clone());
        }
        let restored = Arc::new(harness_media::MediaRefs::new());
        self.restore_refs(session, &restored)?;
        // Built outside the lock (it reads the store); a registry another
        // caller made meanwhile wins, so both hand out the same chips.
        Ok(self
            .session_refs
            .lock()
            .map_err(|_| "session refs poisoned".to_string())?
            .entry(session.to_string())
            .or_insert(restored)
            .clone())
    }

    /// Stage the media chips of a session's earlier turns from the full
    /// stored transcript (not the compacted context, which may have dropped
    /// the message that introduced a chip).
    fn restore_refs(&self, session: &str, refs: &harness_media::MediaRefs) -> Result<(), String> {
        let store = self.store()?;
        let failed = |e: HistoryError| format!("restoring attachments for session {session}: {e}");
        let messages = store
            .messages_typed_after::<harness_llm::ChatMessage>(session, -1)
            .map_err(failed)?;
        let turns: Vec<&harness_llm::MessageContent> = messages
            .iter()
            .filter(|m| m.role == "user")
            .filter_map(|m| m.content.as_ref())
            .collect();
        if turns.is_empty() {
            return Ok(());
        }
        let root = PathBuf::from(store.session_meta(session).map_err(failed)?.workspace);
        refs.restore(
            turns
                .into_iter()
                .map(|content| (content.as_text(), stored_media(content, &root))),
        );
        Ok(())
    }

    /// The media library for a project root, created (and its change feed
    /// forwarded as `media.changed`) on first sight. Keyed by the canonical
    /// root so two spellings of one project share a library.
    fn media_library_for(&self, root: &Path) -> Arc<harness_media::MediaLibrary> {
        let key = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let mut libraries = self
            .media_libraries
            .lock()
            .expect("media libraries poisoned");
        if let Some(existing) = libraries.get(&key) {
            return existing.clone();
        }
        let dir = harness_runtime::media::load().output_dir_rel();
        let library = Arc::new(harness_media::MediaLibrary::new(&key, dir));
        libraries.insert(key, library.clone());
        self.watch_media(library.clone());
        library
    }

    /// Forward every library change as a `media.changed` event carrying the
    /// whole list, tagged with the session whose item changed. Holds only a
    /// weak handle, so the forwarder ends with the library.
    fn watch_media(&self, library: Arc<harness_media::MediaLibrary>) {
        let mut changes = library.changes();
        let weak = Arc::downgrade(&library);
        let sink = self.sink.clone();
        tokio::spawn(async move {
            while changes.changed().await.is_ok() {
                let Some(library) = weak.upgrade() else { break };
                let session = changes.borrow().session.clone();
                let root = library.root().display().to_string();
                let items = library
                    .items()
                    .into_iter()
                    .map(translate::media_item)
                    .collect();
                let uploads = library
                    .uploads()
                    .into_iter()
                    .map(translate::media_upload)
                    .collect();
                sink.emit(ProtocolEvent::MediaChanged {
                    session,
                    root,
                    items,
                    uploads,
                });
            }
        });
    }

    /// The project's media library (generations and in-flight jobs),
    /// newest first — the cold-load counterpart of `media.changed`.
    pub fn list_media(&self, root: &Path) -> Vec<harness_protocol::MediaItem> {
        self.media_library_for(root)
            .items()
            .into_iter()
            .map(translate::media_item)
            .collect()
    }

    /// Delete a generation that never produced anything (failed,
    /// cancelled, timed out) from the project's library. A rendering job is
    /// cancelled instead, and a finished one owns a file, so both refuse.
    pub fn delete_media(&self, root: &Path, id: &str) -> Result<(), String> {
        let library = self.media_library_for(root);
        let item = library
            .items()
            .into_iter()
            .find(|i| i.id == id)
            .ok_or_else(|| format!("no generation {id} in {}", root.display()))?;
        if !item.status.is_terminal() {
            return Err(format!(
                "generation {id} is still {}; cancel it first",
                item.status.as_str()
            ));
        }
        if item.status == harness_media::MediaStatus::Succeeded {
            return Err(format!(
                "generation {id} has an output; delete its file instead"
            ));
        }
        library
            .remove(id)
            .map_err(|e| format!("couldn't delete generation {id}: {e}"))
    }

    /// Cancel an in-flight generation from the client (no agent turn
    /// involved) and mark it cancelled in whichever library holds it. A row
    /// no process here is running (one left behind by a process that exited)
    /// settles even when the provider no longer knows the job, so its cancel
    /// is never a dead click.
    pub async fn cancel_media(&self, id: &str) -> Result<(), String> {
        let libraries: Vec<Arc<harness_media::MediaLibrary>> = self
            .media_libraries
            .lock()
            .expect("media libraries poisoned")
            .values()
            .cloned()
            .collect();
        let running_here = libraries
            .iter()
            .any(|l| l.in_flight(None).iter().any(|i| i.id == id));
        // Each library's unsettled row for this id, read once: what a cancel
        // settles, and what makes a provider's refusal safe to look past.
        let held: Vec<(Arc<harness_media::MediaLibrary>, harness_media::MediaItem)> = libraries
            .into_iter()
            .filter_map(|library| {
                let item = library
                    .items()
                    .into_iter()
                    .find(|i| i.id == id && !i.status.is_terminal())?;
                Some((library, item))
            })
            .collect();
        let remote = if harness_media::local::is_local_job_id(id) {
            // A running local job stops through the provider; a queued one
            // is skipped once its row reads cancelled (below).
            if let Some(local) = harness_media::local::installed() {
                local.cancel(id).await;
            }
            Ok(())
        } else {
            match harness_runtime::media::api() {
                Some(api) => harness_media::QueueClient::new(&api.base_url, api.api_key)
                    .cancel(id)
                    .await
                    .map_err(|e| e.to_string()),
                None => Err(harness_media::MEDIA_NO_KEY.to_string()),
            }
        };
        if let Err(e) = remote {
            // Only an orphan (a row nothing here runs) settles past a
            // refusal; a live job, or an id no library knows, reports it.
            if running_here || held.is_empty() {
                return Err(e);
            }
            tracing::info!("settling orphaned generation {id} as cancelled (provider: {e})");
        }
        for (library, mut item) in held {
            item.status = harness_media::MediaStatus::Cancelled;
            item.completed_at = Some(harness_media::library::now_unix());
            item.progress = None;
            if let Err(e) = library.record(item.clone()) {
                tracing::warn!("could not record the cancel of {id}: {e}");
                library.upsert(item);
            }
        }
        Ok(())
    }

    /// Image/video models for pickers, optionally one kind: the hub's plus
    /// the on-device ones (which are all that's listed when the hub is
    /// unreachable, e.g. offline).
    pub async fn media_models(
        &self,
        kind: Option<&str>,
        refresh: bool,
    ) -> Result<Vec<harness_protocol::MediaModelSummary>, String> {
        let api = harness_runtime::media::api();
        let base = api
            .as_ref()
            .map(|a| a.base_url.clone())
            .unwrap_or_else(|| harness_core::DEFAULT_BASE_URL.to_string());
        let http = harness_http::client();
        let cache = harness_media::catalog_cache_path(&base);
        let key = api.as_ref().map(|a| a.api_key.as_str());
        let hub = if refresh {
            harness_media::Catalog::refresh(&http, &base, key, cache.as_deref()).await
        } else {
            harness_media::Catalog::load(&http, &base, key, cache.as_deref()).await
        };
        let local = harness_media::local::installed()
            .map(|l| l.models())
            .unwrap_or_default();
        let catalog = match hub {
            Ok(hub) => hub.merged(local),
            Err(e) if !local.is_empty() => {
                tracing::warn!("{e}; listing only on-device media models");
                harness_media::Catalog::from_models(local)
            }
            Err(e) => return Err(e),
        };
        let kind = kind.and_then(|k| match k {
            "image" => Some(harness_media::MediaKind::Image),
            "video" => Some(harness_media::MediaKind::Video),
            _ => None,
        });
        Ok(catalog
            .search(kind, None)
            .into_iter()
            .map(translate::media_model)
            .collect())
    }

    /// Where generations made under `root` go on the hub. When nothing is
    /// set, the hub's default is named by asking who the key belongs to;
    /// offline (or without a key) it stays unnamed.
    pub async fn media_destination(&self, root: &Path) -> harness_protocol::MediaDestination {
        let resolved = harness_runtime::media::destination_for(root);
        let api = harness_runtime::media::api();
        let repo = match resolved.repo {
            Some(repo) => Some(repo),
            None => match &api {
                Some(api) => match harness_runtime::media::hub_default_repo(api).await {
                    Ok(repo) => Some(repo),
                    Err(e) => {
                        tracing::info!("naming the hub's default media repository: {e}");
                        None
                    }
                },
                None => None,
            },
        };
        let base = api
            .as_ref()
            .map(|a| a.base_url.clone())
            .unwrap_or_else(|| harness_core::DEFAULT_BASE_URL.to_string());
        let web_url = repo
            .as_deref()
            .and_then(harness_media::parse_destination)
            .map(|(ns, name)| harness_media::repo_web_url(&base, &ns, &name));
        harness_protocol::MediaDestination {
            repo,
            source: resolved.source.as_str().to_string(),
            web_url,
        }
    }

    /// The namespaces (and their repositories) the key can send
    /// generations to, for the destination picker.
    pub async fn media_namespaces(&self) -> Result<Vec<harness_protocol::MediaNamespace>, String> {
        let api = harness_runtime::media::api().ok_or_else(|| {
            "set an Oxen API key (Settings → Connection) to list repositories".to_string()
        })?;
        let hub = harness_media::HubRepos::connect(&api.base_url, api.api_key);
        let namespaces = hub
            .destinations()
            .await
            .map_err(|e| format!("listing hub repositories: {e}"))?;
        Ok(namespaces
            .into_iter()
            .map(translate::media_namespace)
            .collect())
    }

    /// Send the project's generations to `repo` (`namespace/name`) after
    /// the hub confirms the key can write there (or create it), or with
    /// `None` go back to the project remote / global default. Applies to the
    /// next generation, in chats already open too.
    pub async fn set_media_destination(
        &self,
        root: &Path,
        repo: Option<&str>,
    ) -> Result<harness_protocol::MediaDestination, String> {
        let api = harness_runtime::media::api();
        harness_runtime::media::choose_destination(root, repo, api.as_ref())
            .await
            .map_err(|e| e.to_string())?;
        Ok(self.media_destination(root).await)
    }

    /// Complete a session's tool registry and derive its run config: the
    /// session-scoped canvas/viewer/preview tools, the user's saved tool
    /// preferences applied to the complete set, the `skill` tool when enabled
    /// skills exist, the permission gate, and a system prompt gated on what
    /// actually survived.
    fn finish_tools(
        &self,
        tools: &mut ToolRegistry,
        session: &str,
        model_label: &str,
        context_window: Option<usize>,
        workspace_root: &Path,
    ) -> Result<AgentConfig, String> {
        let previous_workbench = self
            .workbenches
            .lock()
            .map_err(|e| e.to_string())?
            .get(session)
            .cloned();
        let gate = previous_workbench
            .as_ref()
            .map(|engine| engine.gate.clone())
            .unwrap_or_else(|| {
                Arc::new(harness_permissions::PermissionGate::new(
                    workspace_root,
                    Arc::new(HostApprover {
                        sink: self.sink.clone(),
                        session: session.into(),
                        pending: self.pending_approvals.clone(),
                    }),
                ))
            });
        // The canvas and the file viewer both show project files through the
        // sandbox (the host-surface pattern). The workspace was validated by
        // agent_parts.
        if let Ok(workspace) = Workspace::new(workspace_root) {
            tools.register_typed(CanvasTool::new(
                Arc::new(HostCanvasSink {
                    root: workspace_root.into(),
                    sink: self.sink.clone(),
                    session: session.to_string(),
                }),
                workspace.clone(),
            ));
            tools.register_typed(harness_tools::OpenFileTool::new(
                workspace,
                Arc::new(HostViewerSink {
                    sink: self.sink.clone(),
                    session: session.to_string(),
                }),
            ));
        }
        // Live preview: the dev-server trio plus the sight pair (screenshot +
        // console), sharing the service-wide manager so preview surfaces and
        // commands see the servers the tools start.
        let preview_sink = match &self.hooks.preview_sink {
            Some(factory) => factory(session),
            None => Arc::new(ProtocolPreviewSink {
                sink: self.sink.clone(),
                session: session.to_string(),
            }),
        };
        let (start_server, stop_server, server_logs) = harness_preview::session_tools(
            self.dev_servers.clone(),
            session,
            workspace_root,
            preview_sink,
        );
        // Auto-verify (Settings → Preview) decides how hard the model is
        // pushed to look at what it built before reporting done.
        let verify_hint = if harness_runtime::preview::auto_verify() {
            "The user can see the live app in the Preview panel next to the chat. \
             After each batch of code edits, verify your work before reporting \
             done: call preview_screenshot to look at the app and preview_console \
             to check for browser errors, and fix what you find."
        } else {
            "The user can see the live app in the Preview panel next to the chat. \
             The preview_screenshot and preview_console tools are available when \
             you need to check the running app."
        };
        tools.register_typed(start_server.with_verify_hint(verify_hint));
        tools.register_typed(stop_server);
        tools.register_typed(server_logs);
        let preview_lens = match &self.hooks.preview_lens {
            Some(factory) => factory(session),
            None => Arc::new(NoScreenshotLens),
        };
        let (screenshot, console) =
            harness_preview::sight_tools(self.dev_servers.clone(), session, preview_lens);
        tools.register_typed(screenshot);
        tools.register_typed(console);
        // Image/video generation: the session's reference registry, the
        // project's shared library, and spend confirmation through the same
        // question bridge `ask_user_question` uses.
        let asker: Arc<dyn harness_tools::QuestionAsker> =
            if self.external.as_ref().is_some_and(|c| !c.questions) {
                Arc::new(NullAsker)
            } else {
                Arc::new(HostAsker {
                    sink: self.sink.clone(),
                    session: session.to_string(),
                    pending: self.pending_questions.clone(),
                })
            };
        let media_ctx = harness_media::MediaContext::new(
            session,
            workspace_root,
            harness_runtime::media::prefs_for(workspace_root),
            harness_runtime::media::api(),
            self.refs_for(session)?,
            self.media_library_for(workspace_root),
            Arc::new(harness_media::AskerSpendConfirm(asker.clone())),
        )
        // Switching the project's destination reaches this chat's next
        // generation.
        .with_destination(harness_runtime::media::destination_resolver(
            workspace_root.to_path_buf(),
        ))
        .with_asides(tools.asides());
        let workbench = Arc::new(crate::workbench::Workbench {
            features: self.features,
            docs: harness_runtime::documents::Documents::new(workspace_root)
                .map_err(|e| e.to_string())?,
            session: session.into(),
            sink: self.sink.clone(),
            gate: gate.clone(),
            client: (self.client_factory)(harness_core::DEFAULT_MODEL),
            store: self.store()?,
            media: Arc::new(
                harness_media::MediaContext::new(
                    session,
                    workspace_root,
                    harness_runtime::media::prefs_for(workspace_root),
                    harness_runtime::media::api(),
                    self.refs_for(session)?,
                    self.media_library_for(workspace_root),
                    Arc::new(harness_media::AskerSpendConfirm(asker.clone())),
                )
                .with_destination(harness_runtime::media::destination_resolver(
                    workspace_root.to_path_buf(),
                )),
            ),
            lifecycle: previous_workbench
                .as_ref()
                .map(|engine| engine.lifecycle.clone())
                .unwrap_or_default(),
        });
        self.workbenches
            .lock()
            .map_err(|e| e.to_string())?
            .insert(session.into(), workbench.clone());
        let view_host: Arc<dyn harness_tools::views::ViewHost> =
            Arc::new(crate::workbench::WorkbenchView(workbench));
        tools.register_typed(harness_tools::views::ListViewsTool(view_host.clone()));
        tools.register_typed(harness_tools::views::OpenViewTool(view_host.clone()));
        tools.register_typed(harness_tools::views::InspectViewTool(view_host.clone()));
        tools.register_typed(harness_tools::views::RunWorkflowTool(view_host.clone()));
        if self.features.workbench_customization {
            tools.register_typed(harness_tools::views::DevelopViewTool(view_host));
        }
        let (media_models, generate_image, generate_video, media_status) =
            harness_media::session_tools(media_ctx);
        tools.register_typed(media_models);
        tools.register_typed(generate_image);
        tools.register_typed(generate_video);
        tools.register_typed(media_status);
        harness_runtime::tools::load().apply(tools);
        // Skills load on demand through the `skill` tool; it's only
        // registered when the user has enabled skills, so an empty set costs
        // no prompt tokens.
        if let Some(skill_tool) = harness_runtime::skills::enabled_tool(workspace_root) {
            tools.register_typed(skill_tool);
        }

        let conventions = harness_runtime::context_files::discover(workspace_root);
        // Path-scoped conventions stay out of the prompt; the fs tools surface
        // them the first time the model touches a file they govern.
        if let Some(files) = tools.files() {
            files.set_rules(conventions.path_rules());
        }
        let system_prompt = format!(
            "{}{}{}",
            harness_agent::system_prompt_with_env(
                harness_agent::OptionalTools::from_registry(tools).with_agents(
                    harness_runtime::tools::load().is_enabled(harness_agent::FLEET_TOOL)
                ),
                workspace_root
            ),
            // The repository's own conventions (AGENTS.md and friends) before
            // the user's project metadata: general to specific, most
            // authoritative last.
            conventions.prompt_section(),
            harness_runtime::project::prompt_section(workspace_root)
        );
        let mut system_prompt = system_prompt;
        if let Some(client) = &self.external {
            for text in client
                .servers
                .iter()
                .filter_map(|s| s.instructions.as_deref())
            {
                system_prompt.push_str("\n\nMCP server instructions\n");
                system_prompt.push_str(text);
            }
        }
        let limits = harness_runtime::limits::load();
        Ok(AgentConfig {
            model: model_label.to_string(),
            system_prompt: Some(system_prompt),
            context_window,
            // The catalog-reported reply ceiling, when a fetch has cached it
            // (misses for local aliases — they fall back to the reserve).
            max_output_tokens: harness_local::limits::max_output_tokens(model_label),
            // Whether the model takes pictures at all (a known text-only
            // model gets notes in place of images, never a rejected request).
            accepts_images: harness_local::limits::accepts_images(model_label),
            attachment_root: Some(workspace_root.to_path_buf()),
            initial_attachments: harness_runtime::project::binary_context_paths(workspace_root),
            compression: harness_runtime::compression::mode(),
            // Retry attempts and failed turns append to
            // ~/.oxen-harness/errors.jsonl so a developer can dig in later.
            error_log: harness_config::paths::errors_log().ok(),
            // Every model call appends its size, cache-prefix classification,
            // latency, and reported usage to ~/.oxen-harness/requests.jsonl,
            // so cost and cache behavior stay diagnosable per request.
            request_log: harness_config::paths::requests_log().ok(),
            // Spend limits and summary routing from ~/.oxen-harness/limits.json
            // (both off by default).
            budget: limits
                .max_session_tokens
                .map(harness_agent::SessionBudget::new),
            // A snapshot of the workspace before each turn's first edit, so a
            // rewind can restore the files along with the conversation.
            checkpoints: limits
                .checkpoints_enabled()
                .then(|| harness_agent::TurnCheckpoints::for_workspace(workspace_root))
                .flatten(),
            // One wallet for every subagent of a turn, shared with the fleet
            // spawner built from this config.
            tree: Some(Arc::new(harness_agent::TreeBudget::new(
                harness_agent::TreeLimits {
                    max_tokens: limits
                        .max_tree_tokens
                        .map(|n| n as u64)
                        .unwrap_or(harness_agent::TreeLimits::default().max_tokens),
                    max_parallel: limits
                        .max_tree_parallel
                        .unwrap_or(harness_agent::TreeLimits::default().max_parallel),
                    ..Default::default()
                },
            ))),
            // Route the work that doesn't need the session model: compaction
            // summaries and fleet/review lanes.
            roles: harness_agent::ModelRoles {
                smol: limits.smol_model,
                summary: limits.summary_model,
                study: limits.study_model,
            },
            // Side work thinks lightly; a refused level is retried without one.
            efforts: harness_agent::RoleEfforts {
                summary: limits.reasoning_effort.summaries,
                side: limits.reasoning_effort.side_tasks,
                subagent: limits.reasoning_effort.subagents,
            },
            // A model that keeps failing hands the call to the next one rather
            // than ending the turn.
            retry: harness_agent::RetryPolicy {
                fallback_models: limits.fallback_models,
                ..Default::default()
            },
            // Gate tool calls behind the permission layer, with approval
            // prompts carried over the protocol (agent.approval_request ↔
            // answer_approval). Fleet/review subagents get the gate's
            // auto-deny form automatically.
            permissions: Some(gate),
            // A local model whose server has exited (the memory guard stopped
            // it) reports why instead of a bare connection error.
            local_stop_reason: Some(harness_agent::LocalStopReason::new(|model| {
                harness_local::memory::recent_stop(model).map(|n| n.message)
            })),
            // Freeze each call's cost onto its usage row at today's rates.
            price_book: Some(harness_agent::PriceBook::new(
                harness_local::rates::for_ledger,
            )),
            // A subagent on another model (a role, a combo stage) reaches
            // that model's own endpoint, with that model's limits.
            endpoints: Some(self.endpoints()),
            ..AgentConfig::default()
        })
    }

    /// The host's directory of models, for subagents that run on a model
    /// other than their chat's. Starts nothing: a local model answers only
    /// while its server is the one running (see `review_models`, which
    /// loads a local review model before the reviewers ask).
    fn endpoints(&self) -> harness_agent::Endpoints {
        let factory = self.client_factory.clone();
        let local_server = self.local_server.clone();
        harness_agent::Endpoints::new(move |model| {
            if let Ok(id) = installed_local_id(model) {
                // Held while a model loads: it can't be asked about yet.
                let Ok(mut guard) = local_server.try_lock() else {
                    return Some(unreachable_model(
                        "a local model is loading; try again in a moment".to_string(),
                    ));
                };
                let live = guard.as_mut().and_then(|server| {
                    (server.model_id() == id && server.is_alive())
                        .then(|| (server.base_url().to_string(), server.context_size()))
                });
                return Some(match live {
                    Some((base_url, context)) => harness_agent::ModelEndpoint {
                        client: Some(OxenClient::new(base_url, "local", &id)),
                        context_window: Some(context as usize),
                        max_output_tokens: None,
                        // llama-server runs it without a vision projector.
                        accepts_images: Some(false),
                        unavailable: None,
                    },
                    // Never the session's client: the hub has not heard of
                    // a local model, and another model's server would
                    // answer under the wrong name.
                    None => unreachable_model(format!(
                        "it runs on this machine and isn't loaded (one local model runs at a \
                         time; put the chat on {id}, or give this role a cloud model)"
                    )),
                });
            }
            Some(match factory(model) {
                Ok(client) => harness_agent::ModelEndpoint {
                    client: Some(client),
                    context_window: harness_local::limits::context_window(model),
                    max_output_tokens: harness_local::limits::max_output_tokens(model),
                    accepts_images: harness_local::limits::accepts_images(model),
                    unavailable: None,
                },
                Err(e) => unreachable_model(e),
            })
        })
    }

    /// Register the `spawn_agents` tool on a session's registry: the spawner
    /// snapshots the registry *before* the tool registers (subagents get
    /// every tool except the fleet itself — one level deep, no fork bombs)
    /// and is kept so a turn can wire its stop signal to it. Skipped entirely
    /// when the user disabled the tool.
    fn register_fleet(
        &self,
        session: &str,
        tools: &mut ToolRegistry,
        client: &OxenClient,
        config: &AgentConfig,
        workspace_root: &Path,
        usage_store: Arc<HistoryStore>,
    ) {
        let spawner = Arc::new(
            harness_agent::FleetSpawner::new(client.clone(), tools.clone(), config.clone())
                .with_workspace(workspace_root)
                .with_store(usage_store)
                .with_session(session),
        );
        let sink: Arc<dyn harness_agent::fleet::FleetSink> = Arc::new(HostFleetSink::new(
            self.sink.clone(),
            session.to_string(),
            harness_protocol::FleetSource::Turn,
            self.fleet_cancels.clone(),
        ));
        spawner.register_tools(tools, sink);
        harness_runtime::tools::load().apply(tools);
        spawner.set_agent_policy(tools);
        self.fleet_spawners
            .lock()
            .expect("fleet spawners poisoned")
            .insert(session.to_string(), spawner);
    }

    /// Build an agent for a brand-new session (creates the session row).
    fn new_agent(
        &self,
        client: OxenClient,
        model_label: &str,
        context_window: Option<usize>,
        mode: &str,
        workspace_root: &Path,
    ) -> Result<Agent, String> {
        let store = self.store()?;
        let session = store
            .create_session(&SessionMeta {
                workspace: workspace_root.display().to_string(),
                model: model_label.to_string(),
                provider: "oxen".into(),
                base_url: client.base_url().to_string(),
                mode: mode.to_string(),
                context_window: context_window.map(|w| w as i64),
                ..Default::default()
            })
            .map_err(|e| e.to_string())?;
        let (mut tools, store) = self.agent_parts(workspace_root, &session)?;
        let config = self.finish_tools(
            &mut tools,
            &session,
            model_label,
            context_window,
            workspace_root,
        )?;
        self.register_fleet(
            &session,
            &mut tools,
            &client,
            &config,
            workspace_root,
            store.clone(),
        );
        let mut agent =
            Agent::new(client, tools, store, session, config).map_err(|e| e.to_string())?;
        agent.set_rules(stream_rules(workspace_root));
        self.install_fork_slot(&mut agent);
        Ok(agent)
    }

    /// Let a `fork: true` lane inherit this agent's conversation: the agent
    /// publishes a snapshot of its transcript to the session's spawner right
    /// before a `spawn_agents` call runs.
    fn install_fork_slot(&self, agent: &mut Agent) {
        if let Some(spawner) = self.fleet_spawner_for(agent.session_id()) {
            agent.set_fork_slot(spawner.fork_slot());
        }
    }

    /// Build an agent bound to an *existing* session, loading its transcript —
    /// used to resume a cold history session without leaking a throwaway
    /// session row. Rooted at `workspace_root` (the session's own directory).
    fn resume_agent(
        &self,
        client: OxenClient,
        model_label: &str,
        context_window: Option<usize>,
        session_id: String,
        workspace_root: &Path,
    ) -> Result<Agent, String> {
        let (mut tools, store) = self.agent_parts(workspace_root, &session_id)?;
        let config = self.finish_tools(
            &mut tools,
            &session_id,
            model_label,
            context_window,
            workspace_root,
        )?;
        self.register_fleet(
            &session_id,
            &mut tools,
            &client,
            &config,
            workspace_root,
            store.clone(),
        );
        let tier = saved_service_tier(&store, &session_id, model_label)?;
        let mut agent = Agent::resume_from_store(client, tools, store, session_id, config)
            .map_err(|e| e.to_string())?;
        agent.set_service_tier(tier);
        // A resumed session is held to the same rules as a fresh one.
        agent.set_rules(stream_rules(workspace_root));
        self.install_fork_slot(&mut agent);
        Ok(agent)
    }

    /// Build a fresh agent for a new session rooted at `root`, reusing the
    /// active local model if any.
    async fn build_fresh_agent(&self, root: &Path) -> Result<Agent, String> {
        let (client, label, ctx) = self.client_for().await?;
        let mode = self.mode_of(&label).await;
        let mut agent = self.new_agent(client, &label, ctx, mode, root)?;
        // The user's last pick was a combo: new chats start on it, as they
        // start on the last model.
        if self.external.is_none() {
            self.adopt_default_combo(&mut agent).await;
        }
        Ok(agent)
    }

    /// Build an agent bound to an existing session id, rooted at `root` (its
    /// own recorded workspace) and on its own recorded model, without leaking
    /// a throwaway session row.
    async fn build_resumed_agent(&self, session_id: String, root: &Path) -> Result<Agent, String> {
        let (client, label, ctx) = self.client_for_session(&session_id).await?;
        self.resume_agent(client, &label, ctx, session_id, root)
    }

    // --- Cache & lifecycle ----------------------------------------------------

    /// The active project's directory, falling back to the launch directory.
    pub async fn active_root(&self) -> PathBuf {
        let p = self.active_project.lock().await.clone();
        if p.as_os_str().is_empty() {
            launch_dir()
        } else {
            p
        }
    }

    /// The agent handle for a session id, if one is live in memory.
    pub async fn agent_for(&self, id: &str) -> Option<Arc<Mutex<Agent>>> {
        self.agents.lock().await.get(id).cloned()
    }

    /// A session's recorded working directory (its project), read from the
    /// store; falls back to the launch directory when unknown.
    pub fn session_workspace(&self, id: &str) -> PathBuf {
        self.store()
            .ok()
            .and_then(|s| s.session_meta(id).ok())
            .map(|m| PathBuf::from(m.workspace))
            .unwrap_or_else(launch_dir)
    }

    /// The `spawn_agents` spawner for a session, if one is registered.
    pub fn fleet_spawner_for(&self, session: &str) -> Option<Arc<harness_agent::FleetSpawner>> {
        self.fleet_spawners
            .lock()
            .expect("fleet spawners poisoned")
            .get(session)
            .cloned()
    }

    /// The live agent for a session, rehydrating it from the database if it
    /// isn't cached (evicted, or the first turn after a cold resume). The DB
    /// is the source of truth, so a rebuilt agent continues the exact
    /// conversation, in the session's own workspace.
    pub async fn agent_or_build(&self, session: &str) -> Result<Arc<Mutex<Agent>>, String> {
        if let Some(a) = self.agent_for(session).await {
            return Ok(a);
        }
        let root = self.session_workspace(session);
        let agent = self.build_resumed_agent(session.to_string(), &root).await?;
        let arc = Arc::new(Mutex::new(agent));
        Ok(self
            .agents
            .lock()
            .await
            .entry(session.to_string())
            .or_insert(arc)
            .clone())
    }

    /// Release cached agents we don't need in memory: everything except the
    /// current chat and any whose turn is still running. Dropped chats live
    /// on in the store and rehydrate via [`Self::agent_or_build`].
    pub async fn evict_idle(&self) {
        let current = { self.current.lock().await.clone() };
        let kept: std::collections::HashSet<String> = {
            let mut agents = self.agents.lock().await;
            agents.retain(|id, arc| {
                Some(id.as_str()) == current.as_deref() || arc.try_lock().is_err()
            });
            agents.keys().cloned().collect()
        };
        // The fleet-spawner and task maps mirror the agents map, so evict in
        // lockstep.
        self.fleet_spawners
            .lock()
            .expect("fleet spawners poisoned")
            .retain(|id, _| kept.contains(id));
        self.session_tasks
            .lock()
            .expect("session tasks poisoned")
            .retain(|id, _| kept.contains(id));
        self.drop_idle_local_server().await;
    }

    /// Register an agent under its session id, make it the current chat, then
    /// evict any now-idle background agents.
    pub async fn install_agent(&self, agent: Agent) -> SessionInfo {
        let info = self.info_for(&agent);
        self.agents
            .lock()
            .await
            .insert(info.session_id.clone(), Arc::new(Mutex::new(agent)));
        *self.current.lock().await = Some(info.session_id.clone());
        self.evict_idle().await;
        info
    }

    /// The current chat's agent, lazily building one on first use so a host
    /// always opens even without an API key configured.
    pub async fn current_agent(&self) -> Result<Arc<Mutex<Agent>>, String> {
        // Read + drop the `current` guard before locking `agents` — never
        // hold both, so the two maps can't form a lock-ordering cycle.
        let current = { self.current.lock().await.clone() };
        if let Some(id) = current {
            if let Some(a) = self.agent_for(&id).await {
                return Ok(a);
            }
        }
        let root = self.active_root().await;
        let agent = self.build_fresh_agent(&root).await?;
        let arc = Arc::new(Mutex::new(agent));
        let id = arc.lock().await.session_id().to_string();
        self.agents.lock().await.insert(id.clone(), arc.clone());
        *self.current.lock().await = Some(id);
        Ok(arc)
    }

    /// A session's live vitals.
    pub fn info_for(&self, agent: &Agent) -> SessionInfo {
        SessionInfo {
            model: agent.model().to_string(),
            workspace: self
                .session_workspace(agent.session_id())
                .display()
                .to_string(),
            session_id: agent.session_id().to_string(),
            tokens_used: agent.tokens_used(),
            context_tokens: agent.context_tokens(),
            context_window: agent.context_window(),
            compression_mode: agent.compression_mode().as_str().to_string(),
            // An agent built without a gate asks about nothing.
            permission_mode: agent
                .permission_gate()
                .map_or(PermissionMode::Bypass, |gate| gate.mode())
                .label()
                .to_string(),
            service_tier: agent.service_tier().map(str::to_string),
            service_tiers: harness_local::limits::service_tiers(agent.model()),
            combo: self
                .chat_combo(agent.session_id())
                .ok()
                .flatten()
                .as_ref()
                .map(crate::combo::combo_info),
            // A failed read shows as locked: the safe way to be wrong.
            plan_mode: agent.plan_mode()
                || self.recorded_plan_mode(agent.session_id()).unwrap_or(true),
        }
    }

    // --- Session commands -------------------------------------------------------

    /// Report the current session info, initializing the agent if needed.
    /// A chat mid-turn holds its agent lock for the whole turn, so this
    /// never waits on it: the vitals fall back to what the store knows (see
    /// `Self::mid_turn_info`) rather than stalling a client's boot behind
    /// a turn that may be parked on the user.
    pub async fn session_info(&self) -> Result<SessionInfo, String> {
        let arc = self.current_agent().await?;
        if let Ok(agent) = arc.try_lock() {
            return Ok(self.info_for(&agent));
        }
        let id = { self.current.lock().await.clone() }
            .ok_or_else(|| "no current session".to_string())?;
        Ok(self.mid_turn_info(&id))
    }

    /// The best info available for a session whose agent can't be read
    /// (a turn holds its lock): the model and workspace the store recorded
    /// for it, with the live counters zeroed — a client showing this must
    /// still know which model it is talking to.
    fn mid_turn_info(&self, id: &str) -> SessionInfo {
        let store = self.store.as_ref().ok();
        let model = store
            .and_then(|store| store.session_meta(id).ok())
            .map(|meta| meta.model)
            .unwrap_or_default();
        // The tier the turn was started on: only a model switch changes it,
        // and that can't happen mid-turn.
        let service_tier =
            store.and_then(|store| saved_service_tier(store, id, &model).ok().flatten());
        let workspace = self.session_workspace(id);
        // The running turn's own gate; the saved default only if the lookup
        // fails, which this best-effort readout tolerates.
        let permission_mode = self
            .workbenches
            .lock()
            .ok()
            .and_then(|workbenches| workbenches.get(id).map(|w| w.gate.mode()))
            .unwrap_or_else(|| harness_permissions::policy::PolicySet::load(&workspace).mode);
        SessionInfo {
            service_tiers: harness_local::limits::service_tiers(&model),
            model,
            workspace: workspace.display().to_string(),
            session_id: id.to_string(),
            tokens_used: 0,
            context_tokens: 0,
            context_window: 0,
            compression_mode: harness_runtime::compression::mode().as_str().to_string(),
            permission_mode: permission_mode.label().to_string(),
            service_tier,
            combo: self
                .chat_combo(id)
                .ok()
                .flatten()
                .as_ref()
                .map(crate::combo::combo_info),
            plan_mode: self.recorded_plan_mode(id).unwrap_or(true),
        }
    }

    /// The round-trips `session`'s running turn is parked on (a question or
    /// approval awaiting the client), for replay to a client that missed
    /// the original events.
    pub fn pending_for(&self, session: &str) -> Vec<ProtocolEvent> {
        let mut pending = self.pending_questions.pending_for(session);
        pending.extend(self.pending_approvals.pending_for(session));
        pending
    }

    /// Start a fresh chat session as its own agent. Any in-flight chats keep
    /// running in the background. Returns the new session's info.
    pub async fn new_session(&self) -> Result<SessionInfo, String> {
        let root = self.active_root().await;
        let agent = self.build_fresh_agent(&root).await?;
        Ok(self.install_agent(agent).await)
    }

    /// Switch to an existing session, returning its info and full transcript.
    /// Reuses the session's live agent if one exists; otherwise loads it cold
    /// from history. A chat still mid-turn can't be locked, so its transcript
    /// comes back empty with `running: true`.
    pub async fn resume_session(&self, id: &str) -> Result<SessionView, String> {
        // The session belongs to its own project; opening it enters that
        // project so new chats land in the same directory.
        let workspace = self.session_workspace(id);
        *self.active_project.lock().await = workspace.clone();

        let arc = match self.agent_for(id).await {
            Some(a) => a,
            None => {
                // Cold resume: build an agent bound to the existing session
                // (no throwaway row), then insert via the map entry so a
                // concurrent resume can't leave two behind.
                let agent = self.build_resumed_agent(id.to_string(), &workspace).await?;
                let arc = Arc::new(Mutex::new(agent));
                self.agents
                    .lock()
                    .await
                    .entry(id.to_string())
                    .or_insert(arc)
                    .clone()
            }
        };
        *self.current.lock().await = Some(id.to_string());
        self.evict_idle().await;

        let view = match arc.try_lock() {
            Ok(agent) => {
                let messages = agent
                    .messages()
                    .iter()
                    .map(serde_json::to_value)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| e.to_string())?;
                SessionView {
                    info: self.info_for(&agent),
                    stages: crate::stage_log::in_view(
                        crate::stage_log::read(self.store()?.as_ref(), id)?,
                        messages.len(),
                    ),
                    messages,
                    running: false,
                    pending: Vec::new(),
                }
            }
            // Mid-turn: can't read it. The client keeps its live in-memory
            // thread; the explicit `running` flag says not to touch it. A
            // client that lost that thread (a reload) also gets whatever the
            // turn is waiting on it for, so it can answer instead of hang.
            Err(_) => SessionView {
                info: self.mid_turn_info(id),
                messages: vec![],
                running: true,
                pending: self.pending_for(id),
                stages: Vec::new(),
            },
        };
        Ok(view)
    }

    /// List past chat sessions (those with at least one user message),
    /// newest first.
    pub fn list_sessions(&self) -> Result<Vec<SessionSummary>, String> {
        self.store()?.list_sessions().map_err(|e| e.to_string())
    }

    /// Read a session's raw, persisted transcript straight from the store.
    /// Read-only and never touches the live agent, so it works mid-turn.
    pub fn session_messages(&self, id: &str) -> Result<Vec<serde_json::Value>, String> {
        self.store()?.messages(id).map_err(|e| e.to_string())
    }

    /// Which combo stage and model did each stretch of a session's stored
    /// transcript, indexed into [`Self::session_messages`].
    pub fn session_stages(&self, id: &str) -> Result<Vec<harness_protocol::StageRun>, String> {
        Ok(crate::stage_log::read(self.store()?.as_ref(), id)?.runs)
    }

    /// Permanently delete a chat session: stop any in-flight run first, then
    /// remove it (and its messages) from history, drop any cached live agent,
    /// stop its dev server, and clear it as the current chat if it was active.
    ///
    /// The stop-first matters: deleting history under a running turn would
    /// leave an untracked agent still executing tools against the workspace,
    /// with every later persistence failing. The turn is cancelled and
    /// *awaited* — it deregisters from the running set only after its final
    /// persistence — so nothing survives its own deletion.
    pub async fn delete_session(&self, id: &str) -> Result<(), String> {
        self.cancel_turn(id).await;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while self.cancels.lock().await.contains_key(id) {
            if tokio::time::Instant::now() >= deadline {
                return Err(
                    "this chat is still winding down a run — try deleting again in a moment"
                        .to_string(),
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        // Resolved before the row goes: the workspace is read from it.
        let workspace = self.session_workspace(id);
        self.store()?
            .delete_session(id)
            .map_err(|e| e.to_string())?;
        self.forget_checkpoints(id, &workspace).await;
        self.agents.lock().await.remove(id);
        self.unsent.lock().await.remove(id);
        // A deleted chat's dev server has no owner left.
        self.dev_servers.stop(id).await;
        if let Some(hook) = &self.hooks.on_session_deleted {
            hook(id);
        }
        // Drop the session's fleet spawner and task registry in lockstep
        // with its agent.
        self.fleet_spawners
            .lock()
            .expect("fleet spawners poisoned")
            .remove(id);
        self.session_tasks
            .lock()
            .expect("session tasks poisoned")
            .remove(id);
        // The aside queue outlives agent rebuilds on purpose (see the field
        // docs), so nothing else ever removes it — and a background fleet
        // still pushing into it would keep filling a queue no turn will ever
        // drain. Same for the crash note: the server it describes is stopped.
        self.session_asides
            .lock()
            .expect("session asides poisoned")
            .remove(id);
        self.crash_announced
            .lock()
            .expect("crash announcements poisoned")
            .remove(id);
        let mut current = self.current.lock().await;
        if current.as_deref() == Some(id) {
            *current = None;
        }
        Ok(())
    }

    // --- Turns ---------------------------------------------------------------

    /// Run one user turn for a specific chat, streaming session-tagged
    /// protocol events; returns the final text. Holds only that session's
    /// lock, so turns in other chats keep running concurrently. `attachments`
    /// are host-readable file paths; unreadable ones are skipped so a bad
    /// path never blocks the turn.
    pub async fn run_turn(
        &self,
        session: &str,
        prompt: String,
        attachments: Vec<String>,
    ) -> Result<String, String> {
        // Stage each media attachment under a chip label and name it in the
        // prompt, so the model can hand "[Image #2]" back to the generation
        // tools as a reference.
        let refs = self.refs_for(session)?;
        let mut labels = Vec::new();
        for path in &attachments {
            if let Some(label) = refs.stage(path) {
                let name = Path::new(path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file");
                labels.push(format!("{label} {name}"));
            }
        }
        let prompt = if labels.is_empty() {
            prompt
        } else {
            format!("{prompt}\n\nAttached: {}", labels.join(", "))
        };
        let attachments: Vec<Attachment> = attachments
            .iter()
            .filter_map(|p| Attachment::from_path(p).ok())
            .collect();
        self.execute_turn(
            session,
            TurnKind::Fresh {
                prompt,
                attachments,
            },
        )
        .await
    }

    /// Retry a chat's failed turn (e.g. after its API key was set),
    /// continuing the same conversation. The user message from the failed
    /// attempt is already in the transcript, so this drives it again without
    /// re-appending it. A turn that failed before it could start left its
    /// message in [`Self::unsent`] instead, and is run from the top.
    pub async fn retry_turn(&self, session: &str) -> Result<String, String> {
        self.execute_turn(session, TurnKind::Retry).await
    }

    /// Deliver background results that finished while `session` was idle,
    /// as a turn of their own (see [`Agent::deliver_pending`]). `None` when
    /// there is nothing to deliver or a turn is already running — that turn
    /// drains the results itself.
    pub async fn deliver_pending(&self, session: &str) -> Result<Option<String>, String> {
        if self.cancels.lock().await.contains_key(session) {
            return Ok(None);
        }
        let pending = self
            .session_asides
            .lock()
            .expect("session asides poisoned")
            .get(session)
            .is_some_and(|asides| !asides.is_empty());
        let tasks = self
            .session_tasks
            .lock()
            .expect("session tasks poisoned")
            .get(session)
            .cloned();
        let pending = pending
            || match tasks {
                Some(tasks) => tasks.has_settled_unannounced().await,
                None => false,
            };
        if !pending {
            return Ok(None);
        }
        self.execute_turn(session, TurnKind::Deliver)
            .await
            .map(Some)
    }

    /// The shared body of a turn: rehydrate the agent, register a cancel
    /// token, run the turn while forwarding streamed events, then account for
    /// tokens and release idle background agents.
    ///
    /// A message [`Self::interject`] accepted in the instant *after* the turn
    /// loop's final drain would otherwise be stranded in the agent's buffer
    /// (and lost entirely if the agent is then evicted) — so after a turn
    /// that ended cleanly, any leftover steering runs as its own follow-up
    /// turn, which is what its sender was promised by `accepted: true`. A
    /// *stopped* turn ends cleanly too, which is what makes "send now" work:
    /// cancel the turn and whatever was queued for it runs at once.
    async fn execute_turn(&self, session: &str, kind: TurnKind) -> Result<String, String> {
        self.run_stages(session, kind, &CancellationToken::new())
            .await
            .map(|r| r.text)
    }

    /// Like run_turn, with a caller-owned stop signal active even before setup.
    pub async fn run_controlled(
        &self,
        session: &str,
        prompt: String,
        cancel: &CancellationToken,
    ) -> Result<RunResult, String> {
        self.run_controlled_with(session, prompt, vec![], cancel)
            .await
    }

    /// [`Self::run_controlled`] with files the caller already holds, such as
    /// images a protocol client sent inline.
    pub async fn run_controlled_with(
        &self,
        session: &str,
        prompt: String,
        attachments: Vec<Attachment>,
        cancel: &CancellationToken,
    ) -> Result<RunResult, String> {
        self.run_stages(
            session,
            TurnKind::Fresh {
                prompt,
                attachments,
            },
            cancel,
        )
        .await
    }

    async fn run_stages(
        &self,
        session: &str,
        kind: TurnKind,
        request: &CancellationToken,
    ) -> Result<RunResult, String> {
        let mut kind = kind;
        // An auto combo reviews what a message changed once, not after
        // every turn the review itself sets off.
        let mut reviewed = false;
        loop {
            if request.is_cancelled() {
                return Ok(RunResult {
                    text: String::new(),
                    stop: None,
                });
            }
            let before = self.auto_tree_fingerprint(session);
            let cancel = request.child_token();
            let (result, leftovers, stop) =
                self.execute_one_turn(session, kind, cancel.clone()).await;
            let cut_short = cancel.is_cancelled() || stop.is_some();
            match result {
                Ok(text) if request.is_cancelled() => return Ok(RunResult { text, stop }),
                Ok(text) if leftovers.is_empty() => {
                    let changed_tree =
                        before.is_some() && self.auto_tree_fingerprint(session) != before;
                    let next = self
                        .after_turn(session, changed_tree, reviewed, cut_short)
                        .await;
                    let prompt = match next {
                        crate::combo::AfterTurn::Wait => return Ok(RunResult { text, stop }),
                        crate::combo::AfterTurn::Turn(prompt) => prompt,
                        crate::combo::AfterTurn::Review => {
                            reviewed = true;
                            let review = self.run_code_review(session, None).await;
                            match review {
                                Ok(review) if review.findings > 0 && self.may_fix(session) => {
                                    crate::combo::FIX_PROMPT.to_string()
                                }
                                Ok(review) => {
                                    if review.status == "ok" && review.findings == 0 {
                                        self.auto_notice(session, "The review found no problems.");
                                    }
                                    return Ok(RunResult { text, stop });
                                }
                                // The work is done and saved; a review that
                                // could not run is reported, not fatal.
                                Err(e) => {
                                    self.auto_notice(
                                        session,
                                        &format!("The automatic review didn't run: {e}"),
                                    );
                                    return Ok(RunResult { text, stop });
                                }
                            }
                        }
                    };
                    kind = TurnKind::Fresh {
                        prompt,
                        attachments: Vec::new(),
                    };
                }
                Ok(_) => {
                    // Each is about to reach the model as the follow-up
                    // turn's prompt: announce it like a mid-turn delivery, so
                    // a client tracks one kind of event either way.
                    for text in &leftovers {
                        self.sink.emit(ProtocolEvent::Interjected {
                            session: session.to_string(),
                            text: text.clone(),
                        });
                    }
                    kind = TurnKind::Fresh {
                        prompt: leftovers.join("\n\n"),
                        attachments: Vec::new(),
                    };
                }
                // A failed turn dropped whatever it had not delivered (see
                // `execute_one_turn`); the sender still holds it.
                Err(e) => return Err(e),
            }
        }
    }

    /// Say what an auto combo is doing between turns.
    fn auto_notice(&self, session: &str, text: &str) {
        self.sink.emit(ProtocolEvent::Notice {
            session: session.to_string(),
            kind: "combo_auto".into(),
            text: text.to_string(),
        });
    }

    /// A fingerprint of the uncommitted changes in `session`'s workspace,
    /// for a chat on an auto combo: how the turn loop tells whether a turn
    /// changed anything worth reviewing. `None` for every other chat, so
    /// they never pay for the diff.
    fn auto_tree_fingerprint(&self, session: &str) -> Option<u64> {
        let chat = self.chat_combo(session).ok().flatten()?;
        if !chat.combo.auto || !chat.combo.steps.reviews_changes() {
            return None;
        }
        // No repository: one fixed value, so "nothing to review" reads as
        // unchanged.
        Some(harness_review::tree_fingerprint(&self.session_workspace(session)).unwrap_or(0))
    }

    /// One turn of [`Self::execute_turn`]'s loop. Returns the turn's result
    /// plus any interjections still undelivered after a *successful* turn —
    /// drained here, while the agent is guaranteed alive, because
    /// `evict_idle` below may drop the agent (and its buffer) for background
    /// chats. A failed turn drops them: no `turn.interjected` was sent, so
    /// the client knows they are still its to send, and a copy left in the
    /// buffer would reach the model a second time when it does.
    async fn execute_one_turn(
        &self,
        session: &str,
        kind: TurnKind,
        cancel: CancellationToken,
    ) -> (Result<String, String>, Vec<String>, Option<RunStop>) {
        let (kind, superseded) = match kind {
            TurnKind::Retry => match self.unsent.lock().await.remove(session) {
                Some(UnsentTurn {
                    prompt,
                    attachments,
                }) => (
                    TurnKind::Fresh {
                        prompt,
                        attachments,
                    },
                    None,
                ),
                None => (TurnKind::Retry, None),
            },
            TurnKind::Fresh { .. } => (kind, self.unsent.lock().await.remove(session)),
            TurnKind::Deliver => (kind, None),
        };
        // Get the live agent or rehydrate it from the database.
        let arc = match self.agent_or_build(session).await {
            Ok(arc) => arc,
            Err(e) => {
                self.keep_unsent(session, superseded, kind).await;
                return (Err(e), Vec::new(), None);
            }
        };
        // The user's new message, when the turn has one: a combo's plan
        // check reads it to decide whether to plan first.
        let fresh_prompt = match &kind {
            TurnKind::Fresh { prompt, .. } => Some(prompt.clone()),
            TurnKind::Retry | TurnKind::Deliver => None,
        };
        let sid = session.to_string();
        // A fresh stop signal for this turn, registered before anything that
        // can take time (a local model loading, a combo's plan check), so
        // cancel_turn can fire it without waiting on the agent lock.
        self.cancels
            .lock()
            .await
            .insert(sid.clone(), cancel.clone());
        let ready = {
            let mut agent = arc.lock().await;
            // The user moved on from a message whose turn never started: it
            // still belongs in the conversation, ahead of the new one.
            let recorded = match superseded {
                Some(old) => agent
                    .record_user_message(old.prompt, old.attachments)
                    .map_err(|e| format!("recording the previous message: {e}")),
                None => Ok(()),
            };
            // Only a new message settles the stage (and spends the one-turn
            // fix and approved-plan flags). A retry or a background delivery
            // continues at the stage the chat recorded, which `ready_agent`
            // has just restored.
            let mut staged = match recorded {
                Ok(()) => self.ready_agent(session, &mut agent).await,
                Err(e) => Err(e),
            };
            if staged.is_ok() && fresh_prompt.is_some() {
                staged = self
                    .stage_for_turn(&mut agent, fresh_prompt.as_deref(), &cancel)
                    .await;
                // The stage may have put the chat on a local model that is
                // not loaded: wake it, as a turn on any dormant chat does.
                if staged.is_ok() {
                    staged = self.ready_agent(session, &mut agent).await;
                }
            }
            staged.map(|()| agent.model().to_string())
        };
        let model = match ready {
            Ok(model) => model,
            Err(e) => {
                self.cancels.lock().await.remove(session);
                self.keep_unsent(session, None, kind).await;
                return (Err(e), Vec::new(), None);
            }
        };
        // Sending a message is using the model: new chats (and the next
        // launch) start on it. A chat on a combo is using the combo, which
        // is remembered when it is picked; its stage's model is not a pick.
        if !matches!(self.chat_combo(session), Ok(Some(_))) {
            let local = installed_local_id(&model).is_ok();
            self.remember_last_model(session, &model, local).await;
        }

        // The context window is fixed for the turn; capture it once so live
        // usage events can report "% of context". The steering handle rides
        // along so `interject` can reach the turn without the agent lock.
        let (context_window, steer) = {
            let agent = arc.lock().await;
            (agent.context_window(), agent.interjections())
        };
        // Registered ⇒ running ⇒ not finished (see threads::reopen_for_run).
        self.reopen_for_run(&sid);
        self.interjections
            .lock()
            .await
            .insert(sid.clone(), steer.clone());
        // Hand the turn's stop signal to the session's fleet spawner too, so
        // cancelling the turn also stops any fleet launched inside it.
        if let Some(spawner) = self.fleet_spawner_for(&sid) {
            spawner.set_cancel(cancel.clone());
        }
        let saved_delta;
        let stopped_early;
        let stream_batch = StreamBatch::new(self.sink.clone(), sid.clone());
        // A dev server that died between turns is otherwise invisible to the
        // model — ride a one-time note along with the next fresh prompt.
        let crash_note = self.crash_note(&sid);
        let result = {
            let mut agent = arc.lock().await;
            agent.set_cancel_token(cancel.clone());
            let saved_before = agent.tokens_saved();
            self.sink.emit(ProtocolEvent::TurnStarted {
                session: sid.clone(),
            });
            let sink = self.sink.clone();
            let event_batch = stream_batch.clone();
            let event_session = sid.clone();
            let on_event = move |event: &AgentEvent| {
                // Tokens and tool-arg deltas batch; everything else flushes
                // first so ordering on the wire matches the turn exactly.
                if event_batch.absorb(event) {
                    return;
                }
                event_batch.flush();
                if let Some(event) = translate::agent_event(&event_session, context_window, event) {
                    sink.emit(event);
                }
            };
            let r = match kind {
                TurnKind::Fresh {
                    prompt,
                    attachments,
                } => {
                    let prompt = match crash_note {
                        Some(note) => format!("{prompt}\n\n{note}"),
                        None => prompt,
                    };
                    agent
                        .run_turn_with_attachments(prompt, attachments, on_event)
                        .await
                }
                TurnKind::Retry => agent.continue_turn(on_event).await,
                // Emptied since the check above (a turn in between delivered
                // it): nothing to say.
                TurnKind::Deliver => agent
                    .deliver_pending(on_event)
                    .await
                    .map(Option::unwrap_or_default),
            };
            saved_delta = agent.tokens_saved().saturating_sub(saved_before);
            stopped_early = if self.external.is_some() && agent.reply_truncated() {
                Some(RunStop::OutputLimit)
            } else {
                agent.turn_stop().map(RunStop::Guard)
            };
            r
        };
        stream_batch.flush();
        // The turn is over (finished, stopped, or errored): drop its stop
        // signal so a later cancel can't fire against a stale token, and its
        // steering channel so a later interject falls back to a normal prompt.
        self.cancels.lock().await.remove(session);
        self.interjections.lock().await.remove(session);
        self.forget_pending(session);
        // After a successful turn, claim any steering that landed after the
        // final drain — before evict_idle below can drop the buffer with the
        // agent. The caller runs it as its own follow-up turn.
        let undelivered = steer.take_all();
        let leftovers = if result.is_ok() {
            undelivered
        } else {
            Vec::new()
        };
        // Account what compression saved (or would have, in audit mode).
        self.bump_total_tokens_saved(saved_delta);
        // The turn is persisted message-by-message; release idle background
        // agents so memory tracks concurrency, not chat count.
        self.evict_idle().await;
        let result = match result {
            Ok(text) => {
                self.sink.emit(ProtocolEvent::TurnCompleted {
                    session: sid,
                    text: text.clone(),
                });
                Ok(text)
            }
            Err(e) => {
                let error = e.to_string();
                self.sink.emit(ProtocolEvent::TurnFailed {
                    session: sid,
                    error: error.clone(),
                });
                Err(error)
            }
        };
        (result, leftovers, stopped_early)
    }

    /// Hold on to the message of a turn that failed before it started, for a
    /// retry to send. `superseded` is an earlier one that is still not in the
    /// transcript either: the two go out together.
    async fn keep_unsent(&self, session: &str, superseded: Option<UnsentTurn>, kind: TurnKind) {
        let TurnKind::Fresh {
            prompt,
            attachments,
        } = kind
        else {
            return;
        };
        let unsent = match superseded {
            Some(mut old) => {
                old.prompt = format!("{}\n\n{prompt}", old.prompt);
                old.attachments.extend(attachments);
                old
            }
            None => UnsentTurn {
                prompt,
                attachments,
            },
        };
        self.unsent.lock().await.insert(session.to_string(), unsent);
    }

    /// Stop the in-flight turn for `session`, if any. Fires that turn's
    /// cancellation token, which breaks the streaming read and drops the HTTP
    /// connection. The turn returns its partial reply and settles normally; a
    /// no-op if the session isn't currently running.
    pub async fn cancel_turn(&self, session: &str) {
        if let Some(token) = self.cancels.lock().await.get(session) {
            token.cancel();
        }
        // A turn parked on the user (a question, an approval) never polls its
        // stop signal — the tool is awaiting an answer. Dropping the parked
        // channels returns the tool with "no answer", and the turn loop then
        // sees the cancel at its next check.
        self.forget_pending(session);
    }

    /// Drop every question/approval `session`'s turn was waiting on.
    fn forget_pending(&self, session: &str) {
        self.pending_questions.forget_session(session);
        self.pending_approvals.forget_session(session);
    }

    /// Stop one running lane (one subagent of a fleet) in `session`; the
    /// rest of its fleet carries on. `false` when it isn't running.
    pub fn cancel_lane(&self, session: &str, lane: &str) -> bool {
        self.fleet_spawner_for(session)
            .is_some_and(|spawner| spawner.tree().cancel(lane))
    }

    /// Hand a running lane a message for its next round (mid-lane steering,
    /// the lane-level twin of [`Self::interject`]). `false` when it isn't
    /// running.
    pub fn interject_lane(&self, session: &str, lane: &str, text: impl Into<String>) -> bool {
        self.fleet_spawner_for(session)
            .is_some_and(|spawner| spawner.tree().interject(lane, text))
    }

    /// Stop one running fleet (a `spawn_agents` call) in `session` without
    /// ending the turn: its lanes settle with whatever they had, the tool
    /// returns the partial report, and the turn carries on. Returns whether
    /// such a fleet was in flight (`false` once it has ended, or ever was).
    pub fn cancel_fleet(&self, session: &str, fleet: &str) -> bool {
        match self
            .fleet_cancels
            .lock()
            .expect("fleet cancels poisoned")
            .get(&(session.to_string(), fleet.to_string()))
        {
            Some(token) => {
                token.cancel();
                true
            }
            None => false,
        }
    }

    /// Deliver a user message into `session`'s *running* turn (mid-turn
    /// steering): it enters the transcript at the turn loop's next safe point,
    /// so the model sees it during the work rather than after. Returns whether
    /// a running turn accepted it — on `false` (no turn in flight) the caller
    /// should send the text as an ordinary prompt instead.
    pub async fn interject(&self, session: &str, text: impl Into<String>) -> bool {
        match self.interjections.lock().await.get(session) {
            Some(handle) => {
                handle.push(text);
                true
            }
            None => false,
        }
    }

    /// Take back every message [`Self::interject`] accepted that the running
    /// turn has not delivered yet (no `turn.interjected` for it), in order —
    /// for a client whose user edited, reordered, or removed something
    /// queued: retract, then interject what should still go. Empty when no
    /// turn is running or nothing is waiting.
    pub async fn retract_interjections(&self, session: &str) -> Vec<String> {
        match self.interjections.lock().await.get(session) {
            Some(handle) => handle.take_all(),
            None => Vec::new(),
        }
    }

    /// Deliver the user's answer to a pending `ask_user_question`, unblocking
    /// the agent. Unknown ids are ignored (the question may have been
    /// cancelled).
    pub fn answer_question(&self, id: &str, answers: Vec<harness_protocol::QuestionAnswer>) {
        self.pending_questions.deliver(
            id,
            answers
                .into_iter()
                .map(translate::question_answer)
                .collect(),
        );
    }

    /// Deliver the user's decision on a pending permission approval,
    /// unblocking the gated tool call. Unknown ids are ignored.
    pub fn answer_approval(&self, id: &str, answer: harness_protocol::ApprovalAnswer) {
        self.pending_approvals.deliver(id, answer);
    }

    // --- Runners (code review) ------------------------------------------------

    /// Run the configurable code-review pipeline for a chat's workspace:
    /// uncommitted changes by default, or PR-style against `base_branch`.
    /// Streams progress via `review.*` / `fleet.*` events, then injects the
    /// findings into the session (as a settled user/assistant exchange) so
    /// follow-up turns can act on them. Holds the session's agent lock for
    /// the duration, so it can't interleave with a running turn;
    /// [`Self::cancel_turn`] stops it.
    pub async fn run_code_review(
        &self,
        session: &str,
        base_branch: Option<String>,
    ) -> Result<harness_protocol::ReviewResult, String> {
        use harness_review::{ReviewError, ReviewEvent};

        let arc = self.agent_or_build(session).await?;
        let root = self.session_workspace(session);
        let target = match base_branch.filter(|b| !b.trim().is_empty()) {
            Some(branch) => harness_review::ReviewTarget::BaseBranch(branch.trim().to_string()),
            None => harness_review::ReviewTarget::Uncommitted,
        };

        let cancel = CancellationToken::new();
        {
            // Registering under the session's key is also the mutual-exclusion
            // check: an existing entry means a turn (or another review) is
            // already in flight, and overwriting its token would orphan its
            // stop button.
            let mut cancels = self.cancels.lock().await;
            if cancels.contains_key(session) {
                return Err("a turn is already running in this chat".to_string());
            }
            cancels.insert(session.to_string(), cancel.clone());
        }
        self.reopen_for_run(session);

        let result = {
            let mut agent = arc.lock().await;
            // The review's model calls go out on this agent, so it needs what
            // a turn gets — above all a dormant local chat's server started.
            if let Err(e) = self.ready_agent(session, &mut agent).await {
                drop(agent);
                self.cancels.lock().await.remove(session);
                return Err(e);
            }
            // On a combo the finders and the verifier run on its review
            // and verify models, not the chat's.
            let models = match self.review_models(session).await {
                Ok(models) => models,
                Err(e) => {
                    drop(agent);
                    self.cancels.lock().await.remove(session);
                    return Err(e);
                }
            };
            let mut runner = harness_review::ReviewRunner::new(
                harness_review::ReviewConfig::load(),
                target.clone(),
                &root,
            )
            .with_cancel(cancel);
            if let Some(models) = models {
                runner = runner.with_models(models);
            }
            let sid = session.to_string();
            let sink = self.sink.clone();
            // Fan-out lanes stream N agents at once; coalesce their tokens
            // like a spawn_agents fleet does.
            let fleet_batch =
                crate::bridges::FleetActivityBatch::new(self.sink.clone(), sid.clone());
            // A fan-out step's lanes are one fleet on the wire, named by step.
            let mut review_fleet = String::new();
            let mut pipeline_tokens = 0usize;
            let run = runner
                .run(&agent, |event| match event {
                    ReviewEvent::StepStarted {
                        index,
                        total,
                        name,
                        agents,
                        seat,
                    } => {
                        sink.emit(ProtocolEvent::ReviewProgress {
                            session: sid.clone(),
                            step: name.clone(),
                            index: *index,
                            total: *total,
                            agents: agents.clone(),
                            stage: seat.as_ref().map(|s| s.stage.clone()),
                            model: seat.as_ref().map(|s| s.model.clone()),
                        });
                        // A fan-out step opens a lanes panel like spawn_agents.
                        if agents.len() > 1 {
                            review_fleet = format!("review-{index}");
                            sink.emit(ProtocolEvent::FleetStarted {
                                session: sid.clone(),
                                fleet: review_fleet.clone(),
                                agents: agents.clone(),
                                source: harness_protocol::FleetSource::Review,
                                call: None,
                            });
                        }
                    }
                    ReviewEvent::Agent(AgentEvent::Token(t)) => {
                        sink.emit(ProtocolEvent::ReviewToken {
                            session: sid.clone(),
                            token: t.clone(),
                        });
                    }
                    ReviewEvent::Agent(AgentEvent::ToolStart { name, .. }) => {
                        sink.emit(ProtocolEvent::ReviewTool {
                            session: sid.clone(),
                            name: name.clone(),
                        });
                    }
                    // A fan-out step's lanes ARE a fleet; the review forwards
                    // the FleetEvent verbatim, so it rides the exact same
                    // translation (and wire format) as a spawn_agents fleet.
                    ReviewEvent::Fleet(event) => fleet_batch.forward(&review_fleet, event),
                    ReviewEvent::StepCompleted { .. } => {
                        fleet_batch.flush_all();
                        if !review_fleet.is_empty() {
                            sink.emit(ProtocolEvent::FleetCompleted {
                                session: sid.clone(),
                                fleet: std::mem::take(&mut review_fleet),
                            });
                        }
                    }
                    ReviewEvent::Completed { tokens_used, .. } => pipeline_tokens = *tokens_used,
                    _ => {}
                })
                .await;
            // A cancelled or failed pipeline never reaches StepCompleted —
            // flush here too so no lane's buffered tail is dropped with it.
            fleet_batch.flush_all();
            match run {
                Ok(report) => {
                    let (user, assistant) = harness_review::session_exchange(&target, &report);
                    agent
                        .inject_exchange(user.clone(), assistant.clone())
                        .map_err(|e| e.to_string())?;
                    // Findings move a combo to its fix stage for the turn
                    // that addresses them.
                    if let Err(e) = self.after_review(&mut agent, report.findings.len()).await {
                        self.sink.emit(ProtocolEvent::Notice {
                            session: session.to_string(),
                            kind: "combo_stage_failed".into(),
                            text: format!("Couldn't move this chat to its fix stage: {e}"),
                        });
                    }
                    Ok(harness_protocol::ReviewResult {
                        status: "ok".into(),
                        user,
                        assistant,
                        findings: report.findings.len(),
                        tokens_used: pipeline_tokens,
                    })
                }
                Err(ReviewError::NothingToReview) => Ok(harness_protocol::ReviewResult {
                    status: "nothing".into(),
                    user: String::new(),
                    assistant: String::new(),
                    findings: 0,
                    tokens_used: 0,
                }),
                Err(ReviewError::Cancelled { tokens_used }) => {
                    Ok(harness_protocol::ReviewResult {
                        status: "cancelled".into(),
                        user: String::new(),
                        assistant: String::new(),
                        findings: 0,
                        // Reviewers that ran before the stop spent real
                        // tokens; report them so counters don't undercount.
                        tokens_used,
                    })
                }
                Err(e) => Err(e.to_string()),
            }
        };
        self.cancels.lock().await.remove(session);
        // Detached reviewers record their own provider usage in the ledger.
        self.evict_idle().await;
        result
    }

    // --- Live settings swaps -----------------------------------------------------

    /// Start a fresh chat on a downloaded local model and make that model
    /// what new chats start on. The model must already be downloaded; like
    /// any chat it loads when first sent to (a running server already
    /// serving it is reused as-is). To move an existing chat onto a local
    /// model instead, see [`Self::set_session_local_model`].
    pub async fn use_local_model(&self, id: &str) -> Result<SessionInfo, String> {
        let (client, id, context) = self.local_client(id).await?;
        let root = self.active_root().await;
        let agent = self.new_agent(client, &id, context, MODE_LOCAL, &root)?;
        let session = agent.session_id().to_string();
        let info = self.install_agent(agent).await;
        self.remember_last_model(&session, &id, true).await;
        // The previous default's server, if nothing else holds it.
        self.drop_idle_local_server().await;
        Ok(info)
    }

    /// Set the context-compression mode: persist it for new chats AND apply
    /// it to the live conversation in place, so a meter toggle takes effect
    /// on the very next model call.
    pub async fn set_compression_mode(
        &self,
        mode: harness_compress::CompressionMode,
    ) -> Result<SessionInfo, String> {
        harness_runtime::compression::set_mode(mode).map_err(|e| e.to_string())?;
        let arc = self.current_agent().await?;
        let mut agent = arc.lock().await;
        agent.set_compression_mode(mode);
        Ok(self.info_for(&agent))
    }

    /// Switch one chat's permission mode for as long as the app runs, leaving
    /// the saved default alone — the composer picker's `--yolo`. It goes
    /// through the session's gate rather than its agent, so it lands mid-turn
    /// too: the very next tool call (and every subagent lane, which shares
    /// the gate's policy) is reviewed under the new mode.
    pub async fn set_session_permission_mode(
        &self,
        session: &str,
        mode: PermissionMode,
    ) -> Result<PermissionMode, String> {
        let gate = self.workbench(session).await?.gate.clone();
        gate.set_session_mode(mode);
        Ok(gate.mode())
    }

    /// Run one chat's model on a provider service tier (e.g. `"ultrafast"`),
    /// or back on its default with `None`. Only a tier the endpoint's catalog
    /// lists for the chat's model is accepted — a tier bills at its own rates,
    /// so a typo must fail loudly rather than quietly run (and be priced) as
    /// something else. Recorded on the session, so the chat comes back on it;
    /// a later model switch clears it.
    pub async fn set_session_service_tier(
        &self,
        session: &str,
        tier: Option<&str>,
    ) -> Result<SessionInfo, String> {
        let tier = tier.map(str::trim).filter(|t| !t.is_empty());
        let arc = self.agent_or_build(session).await?;
        let mut agent = arc
            .try_lock()
            .map_err(|_| "finish the current turn to switch speed".to_string())?;
        let store = self.store()?;
        match tier {
            Some(tier) => {
                let offered = harness_local::limits::service_tiers(agent.model());
                if !offered.iter().any(|t| t == tier) {
                    return Err(format!(
                        "{} doesn't offer the {tier} service tier",
                        agent.model()
                    ));
                }
                store.save_session_state(session, SERVICE_TIER_STATE, &tier)
            }
            None => store.clear_session_state(session, SERVICE_TIER_STATE),
        }
        .map_err(|e| format!("recording the service tier of session {session}: {e}"))?;
        agent.set_service_tier(tier.map(str::to_string));
        Ok(self.info_for(&agent))
    }

    /// Rebuild a session agent's client for its own model (picking up freshly
    /// saved credentials) without disturbing the model choice or the
    /// conversation — the inline "paste a key after a 401 and retry" path.
    pub async fn refresh_client(&self, session: &str) -> Result<(), String> {
        let arc = self.agent_or_build(session).await?;
        let mut agent = arc.lock().await;
        let client = (self.client_factory)(agent.model())?;
        agent.set_client(client.clone());
        // Keep the fleet spawner on the same endpoint, so a spawn_agents
        // fleet launched after the key is set doesn't keep failing.
        if let Some(spawner) = self.fleet_spawner_for(session) {
            spawner.set_client(client);
        }
        Ok(())
    }

    // --- Accounting & notes ----------------------------------------------------

    /// The all-time tokens compression saved (mode `on`) or would have saved
    /// (mode `audit`) across every session.
    pub fn total_tokens_saved(&self) -> Result<usize, String> {
        Ok(self
            .store()?
            .meta_get_i64(TOTAL_TOKENS_SAVED_KEY)
            .map_err(|e| e.to_string())?
            .unwrap_or(0)
            .max(0) as usize)
    }

    /// Add a turn's compression savings to the all-time counter and return
    /// the new grand total. Best-effort: never fails a turn.
    pub fn bump_total_tokens_saved(&self, delta: usize) -> usize {
        if delta == 0 {
            return 0; // the common case (compression off) — skip the DB trip
        }
        let Ok(store) = self.store() else {
            return 0;
        };
        store
            .meta_add_i64(TOTAL_TOKENS_SAVED_KEY, delta as i64)
            .map(|v| v.max(0) as usize)
            .unwrap_or(0)
    }

    /// A one-time note for the model when `session`'s dev server has died
    /// since it was last told — without it the model, having been told the
    /// server "keeps running across turns", would cheerfully point the user
    /// at a preview that is showing a crash.
    pub fn crash_note(&self, session: &str) -> Option<String> {
        let status = self.dev_servers.get(session)?.status();
        if status.phase != harness_preview::PreviewPhase::Error {
            // Healthy again — a later crash is worth announcing afresh.
            self.crash_announced
                .lock()
                .expect("crash announcements poisoned")
                .remove(session);
            return None;
        }
        let message = status.message.unwrap_or_else(|| "it stopped".into());
        let mut announced = self
            .crash_announced
            .lock()
            .expect("crash announcements poisoned");
        if announced.get(session) == Some(&message) {
            return None; // already told them about this one
        }
        announced.insert(session.to_string(), message.clone());
        Some(format!(
            "[system] The dev server for this project is no longer running — {message}. \
             The live preview is showing an error, not the app. If the user's request \
             involves the running app, diagnose why it stopped (dev_server_logs) and \
             restart it with start_dev_server."
        ))
    }

    /// The complete tool set for settings purposes: the workspace defaults
    /// plus the host-bridged tools wired to inert bridges — a settings page
    /// only reads names, descriptions, and schemas. Matches what a real agent
    /// registers, so every manageable tool appears and custom-tool names
    /// can't shadow any of them.
    pub async fn settings_registry(&self) -> Result<ToolRegistry, String> {
        let root = self.active_root().await;
        let workspace = Workspace::new(&root).map_err(|e| e.to_string())?;
        let brave_key = harness_runtime::connection::brave_key_override();
        let mut registry =
            ToolRegistry::default_for_workspace_with_web_key(workspace.clone(), brave_key);
        registry.register_typed(AskUserTool::new(Arc::new(NullAsker)));
        registry.register_typed(CanvasTool::new(Arc::new(NullCanvasSink), workspace.clone()));
        registry.register_typed(harness_tools::OpenFileTool::new(
            workspace,
            Arc::new(NullViewerSink),
        ));
        // Inert dev-server trio + sight pair (fresh manager, never started).
        let (start_server, stop_server, server_logs) = harness_preview::session_tools(
            harness_preview::DevServerManager::new(),
            "settings",
            &root,
            Arc::new(NullPreviewSink),
        );
        registry.register_typed(start_server);
        registry.register_typed(stop_server);
        let media_ctx = harness_media::MediaContext::new(
            "settings",
            &root,
            harness_runtime::media::load(),
            None,
            Arc::new(harness_media::MediaRefs::new()),
            Arc::new(harness_media::MediaLibrary::new(
                &root,
                harness_media::DEFAULT_OUTPUT_DIR,
            )),
            Arc::new(harness_media::NoConfirmSink),
        );
        let (media_models, generate_image, generate_video, media_status) =
            harness_media::session_tools(media_ctx);
        registry.register_typed(media_models);
        registry.register_typed(generate_image);
        registry.register_typed(generate_video);
        registry.register_typed(media_status);
        registry.register_typed(server_logs);
        let (screenshot, console) = harness_preview::sight_tools(
            harness_preview::DevServerManager::new(),
            "settings",
            Arc::new(NullPreviewLens),
        );
        registry.register_typed(screenshot);
        registry.register_typed(console);
        // Inert agent tools (never run — only name/description/schema are
        // read), so the fleet and its companions are manageable like any tool.
        let spawner = Arc::new(harness_agent::FleetSpawner::new(
            OxenClient::new("http://localhost", "", ""),
            ToolRegistry::new(),
            AgentConfig::default(),
        ));
        let sink: Arc<dyn harness_agent::fleet::FleetSink> = Arc::new(NullFleetSink);
        registry.register_typed(harness_agent::FleetTool::new(spawner.clone(), sink.clone()));
        registry.register_typed(harness_agent::MapAgentsTool::new(
            spawner.clone(),
            sink.clone(),
        ));
        registry.register_typed(harness_agent::SendToAgentTool::new(spawner.clone(), sink));
        registry.register_typed(harness_agent::ReadAgentTool::new(spawner.clone()));
        registry.register_typed(harness_agent::AskModelTool::new(spawner));
        registry.register_typed(harness_study::UnderstandingTool::new(&root));
        Ok(registry)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex as StdMutex};

    use harness_agent::AgentEvent;
    use harness_protocol::ProtocolEvent;

    use super::{EventSink, StreamBatch};

    #[derive(Default)]
    struct RecordingSink(StdMutex<Vec<ProtocolEvent>>);

    impl EventSink for RecordingSink {
        fn emit(&self, event: ProtocolEvent) {
            self.0.lock().unwrap().push(event);
        }
    }

    fn token(t: &str) -> AgentEvent {
        AgentEvent::Token(t.to_string())
    }

    fn delta(name: &str, d: &str) -> AgentEvent {
        AgentEvent::ToolDelta {
            index: 0,
            name: name.to_string(),
            delta: d.to_string(),
        }
    }

    #[test]
    fn stream_batch_coalesces_runs_and_preserves_order() {
        let sink = Arc::new(RecordingSink::default());
        let batch = StreamBatch::new(sink.clone(), "s1".into());

        assert!(batch.absorb(&token("Hello ")));
        assert!(batch.absorb(&token("world")));
        // Kind switch: the text run must hit the wire before the args do.
        assert!(batch.absorb(&delta("write_file", "{\"path\"")));
        assert!(batch.absorb(&delta("write_file", ":\"a.txt\"}")));
        // A non-batchable event is the caller's to flush and forward.
        assert!(!batch.absorb(&AgentEvent::ToolPending {
            index: 0,
            name: "write_file".into()
        }));
        batch.flush();

        let events = sink.0.lock().unwrap();
        match &events[..] {
            [ProtocolEvent::Token { session, token }, ProtocolEvent::ToolDelta { name, delta, .. }] =>
            {
                assert_eq!(session, "s1");
                assert_eq!(token, "Hello world");
                assert_eq!(name, "write_file");
                assert_eq!(delta, "{\"path\":\"a.txt\"}");
            }
            other => panic!("expected one coalesced token + one coalesced delta, got {other:?}"),
        }
    }

    #[test]
    fn stream_batch_flushes_when_a_run_reaches_the_size_threshold() {
        let sink = Arc::new(RecordingSink::default());
        let batch = StreamBatch::new(sink.clone(), "s1".into());

        let big = "x".repeat(super::STREAM_BATCH_BYTES);
        assert!(batch.absorb(&delta("write_file", &big)));
        // The oversized run was emitted immediately, without waiting for a flush.
        assert_eq!(sink.0.lock().unwrap().len(), 1);

        assert!(batch.absorb(&delta("write_file", "tail")));
        batch.flush();
        let events = sink.0.lock().unwrap();
        assert_eq!(events.len(), 2);
        match &events[1] {
            ProtocolEvent::ToolDelta { delta, .. } => assert_eq!(delta, "tail"),
            other => panic!("expected the tail delta, got {other:?}"),
        }
    }

    #[test]
    fn stream_batch_flushes_an_aged_run_so_slow_streams_stay_live() {
        let sink = Arc::new(RecordingSink::default());
        let batch = StreamBatch::new(sink.clone(), "s1".into());

        assert!(batch.absorb(&token("slow ")));
        std::thread::sleep(super::STREAM_BATCH_MAX_AGE + std::time::Duration::from_millis(10));
        // Well under the byte threshold, but the run is old — the next push
        // ships it instead of letting a trickling stream look stalled.
        assert!(batch.absorb(&token("drip")));
        let events = sink.0.lock().unwrap();
        match &events[..] {
            [ProtocolEvent::Token { token, .. }] => assert_eq!(token, "slow drip"),
            other => panic!("expected the aged run to flush, got {other:?}"),
        }
    }

    fn progress(call_id: &str, chunk: &str) -> AgentEvent {
        AgentEvent::ToolProgress {
            call_id: call_id.to_string(),
            name: "run_shell".to_string(),
            chunk: chunk.to_string(),
        }
    }

    #[test]
    fn stream_batch_coalesces_live_tool_output_per_call() {
        let sink = Arc::new(RecordingSink::default());
        let batch = StreamBatch::new(sink.clone(), "s1".into());

        // A shell command's output lines ride as one progress event per
        // flush, not one per line…
        assert!(batch.absorb(&progress("c1", "line 1\n")));
        assert!(batch.absorb(&progress("c1", "line 2\n")));
        // …but another call's output (two shells in one wave) is its own run,
        // and text after it comes after it.
        assert!(batch.absorb(&progress("c2", "other\n")));
        assert!(batch.absorb(&token("done")));
        batch.flush();

        let events = sink.0.lock().unwrap();
        match &events[..] {
            [ProtocolEvent::ToolProgress {
                call_id: first,
                chunk: first_chunk,
                ..
            }, ProtocolEvent::ToolProgress {
                call_id: second,
                chunk: second_chunk,
                ..
            }, ProtocolEvent::Token { token, .. }] => {
                assert_eq!(
                    (first.as_str(), first_chunk.as_str()),
                    ("c1", "line 1\nline 2\n")
                );
                assert_eq!((second.as_str(), second_chunk.as_str()), ("c2", "other\n"));
                assert_eq!(token, "done");
            }
            other => panic!("expected two coalesced progress runs then text, got {other:?}"),
        }
    }

    #[test]
    fn stream_batch_splits_deltas_for_different_tools() {
        let sink = Arc::new(RecordingSink::default());
        let batch = StreamBatch::new(sink.clone(), "s1".into());

        assert!(batch.absorb(&delta("write_file", "{}")));
        assert!(batch.absorb(&delta("edit_file", "{}")));
        batch.flush();

        let events = sink.0.lock().unwrap();
        let names: Vec<_> = events
            .iter()
            .map(|e| match e {
                ProtocolEvent::ToolDelta { name, .. } => name.as_str(),
                other => panic!("expected only tool deltas, got {other:?}"),
            })
            .collect();
        assert_eq!(names, ["write_file", "edit_file"]);
    }
}
