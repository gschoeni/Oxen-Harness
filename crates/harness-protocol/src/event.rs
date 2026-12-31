//! Every event a host streams to a client, as one internally-tagged enum.
//!
//! The `type` tag is dotted (`agent.token`, `fleet.started`); the desktop's
//! legacy Tauri channel names derive mechanically from it via [`ProtocolEvent::
//! channel`] (`agent.tool_delta` → `agent://tool-delta`). Field names and the
//! string values of the phase/kind enums are pinned to what the desktop
//! frontend already parses — see `tests/wire.rs` before changing anything.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::dto::Question;

/// Which side of a tool invocation an `agent.tool` event marks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolPhase {
    Start,
    End,
}

/// Whether an `agent.approval` thread marker is awaiting or carrying a decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalPhase {
    Pending,
    Resolved,
}

/// What kind of gated action an approval request covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    Shell,
    FileEdit,
    TaskKill,
    McpTool,
    /// Never sent now that commits and pushes are `run_shell` commands (they
    /// ask as [`Self::Shell`]); kept, with [`Self::Ship`], so clients that
    /// match on the full set still parse.
    GitCommit,
    Ship,
}

/// What launched a fleet: a code-review pipeline step or the model's
/// `spawn_agents` call inside a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FleetSource {
    Review,
    Turn,
}

/// One fleet lane's lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FleetAgentPhase {
    Started,
    Partial,
    Cancelled,
    Done,
    Failed,
}

/// What a `fleet.agent_activity` event carries: streamed text to append, a
/// tool line to replace the lane's status with, a token-counter update, or
/// a one-line note about something the lane did on its own (a refused
/// command, a nudge, a compaction, a retry) — the things that used to make
/// a struggling lane look merely quiet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FleetActivityKind {
    Token,
    Tool,
    Tokens,
    Note,
}

/// A dev server's lifecycle phase (mirrors `harness_preview::PreviewPhase`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreviewPhase {
    Starting,
    Ready,
    Error,
    Stopped,
}

/// A local model's load phase while its server comes online.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LocalPhase {
    Starting,
    Loading,
    Ready,
    Error,
}

/// Everything a host streams to a client. Session-scoped variants carry the
/// session id so one stream can multiplex every chat (background chats
/// included); [`ProtocolEvent::session`] exposes it for routing/filtering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type")]
pub enum ProtocolEvent {
    // --- Turn streaming ------------------------------------------------------
    /// Incremental assistant text.
    #[serde(rename = "agent.token")]
    Token { session: String, token: String },
    /// A tool call started (detail = its JSON arguments) or finished
    /// (detail = its display-truncated result).
    #[serde(rename = "agent.tool")]
    Tool {
        session: String,
        /// The model's id for the call. Calls in one reply may run at the
        /// same time, so a UI pairs the `end` with its `start` by this id.
        #[serde(default)]
        call_id: String,
        phase: ToolPhase,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        failed: bool,
        name: String,
        detail: String,
    },
    /// A chunk of a running tool's output (a shell command streaming), keyed
    /// by the call it belongs to. The full result still arrives on the
    /// `agent.tool` end event.
    #[serde(rename = "agent.tool_progress")]
    ToolProgress {
        session: String,
        call_id: String,
        name: String,
        chunk: String,
    },
    /// An incremental fragment of a tool call's JSON arguments, so a UI can
    /// stream in-progress content (a file being written, a canvas document).
    #[serde(rename = "agent.tool_delta")]
    ToolDelta {
        session: String,
        name: String,
        delta: String,
    },
    /// Live token usage, emitted around each model call within a turn.
    #[serde(rename = "agent.usage")]
    Usage {
        session: String,
        tokens_used: usize,
        context_tokens: usize,
        context_window: usize,
        prompt_tokens_used: usize,
        completion_tokens_used: usize,
    },
    /// How fast the model call in flight is generating: live readings about
    /// four times a second, then one `done` reading per call (with the
    /// endpoint's exact count when `exact`). `tokens_per_sec` is the decode
    /// rate — the wait before the first token is `ttft_ms`, reported apart —
    /// and is absent until the call has decoded long enough to time. A
    /// finished call whose reply arrived in one burst reports its rate over
    /// the whole call instead, with `overall` set.
    #[serde(rename = "agent.throughput")]
    Throughput {
        session: String,
        model: String,
        output_tokens: usize,
        tokens_per_sec: Option<f64>,
        #[serde(default)]
        overall: bool,
        decode_ms: u64,
        ttft_ms: u64,
        exact: bool,
        done: bool,
    },
    /// A one-line notice about something the agent did on its own that a
    /// transcript never shows — for now, a background task's output being
    /// delivered to the model (`kind = "background_task"`).
    #[serde(rename = "agent.notice")]
    Notice {
        session: String,
        kind: String,
        text: String,
    },
    /// Only the saved revision IDs, so the host can open its own local copies.
    #[serde(rename = "agent.memories_used")]
    MemoriesUsed {
        session: String,
        revisions: Vec<String>,
    },
    /// The transcript was compacted to fit the context window.
    #[serde(rename = "agent.compacted")]
    Compacted {
        session: String,
        detail: String,
        /// How many times the run's context has been compacted so far.
        #[serde(default)]
        total: usize,
    },
    /// A transient model-call failure is being retried with backoff.
    #[serde(rename = "agent.retry")]
    Retry {
        session: String,
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        /// The one-line reason, as shown in a notice.
        error: String,
        /// The model this call is moving to, when the retries on the current
        /// one are spent. Absent for an ordinary backoff retry.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        switching_to: Option<String>,
        /// The model whose call failed and the endpoint it was sent to.
        #[serde(default)]
        model: String,
        #[serde(default)]
        endpoint: String,
        /// The HTTP status of the failed reply, when there was one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<u16>,
        /// What the provider actually said (raw error body, or the transport
        /// error chain), for a client's error-detail view. Absent when `error`
        /// already says everything.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// Stale tool output was compressed (or its savings measured, in audit
    /// mode) before a model call.
    #[serde(rename = "agent.compression")]
    Compression {
        session: String,
        mode: String,
        saved_tokens: usize,
        total_saved_tokens: usize,
        results_compressed: usize,
    },

    // --- Turn lifecycle ------------------------------------------------------
    /// A turn began running. HTTP clients that fire-and-forget their turn POST
    /// use these lifecycle events to track the turn on the stream alone.
    #[serde(rename = "turn.started")]
    TurnStarted { session: String },
    /// The turn finished; `text` is the final assistant reply.
    #[serde(rename = "turn.completed")]
    TurnCompleted { session: String, text: String },
    /// The turn ended in an error (auth failure, exhausted retries, …).
    #[serde(rename = "turn.failed")]
    TurnFailed { session: String, error: String },
    /// A chat with a combo moved to another stage, and so (usually) to
    /// another model. Sent when the user picks a stage, when plan mode turns
    /// on or a plan is approved, and when the harness advances a stage by
    /// itself. `reason` says which, in a few words a client can show.
    #[serde(rename = "session.stage")]
    StageChanged {
        session: String,
        combo: String,
        stage: String,
        model: String,
        reason: String,
    },
    /// Plan mode turned on or off for a chat: while on, the working tree is
    /// read-only and the model researches and writes a plan.
    #[serde(rename = "session.plan_mode")]
    PlanMode { session: String, on: bool },
    /// A plan-mode turn finished and left a plan on disk, waiting for the
    /// user to approve it (`path` is relative to the workspace).
    #[serde(rename = "plan.ready")]
    PlanReady {
        session: String,
        path: String,
        text: String,
    },
    /// A message sent with `…/interject` just reached the model: it is in
    /// the transcript and the next round answers it. Until this arrives the
    /// message is only queued — a client shows it as pending and may still
    /// take it back.
    #[serde(rename = "turn.interjected")]
    Interjected { session: String, text: String },
    /// Background work (a `wait: false` generation or fleet, a background
    /// shell task) finished and is waiting to reach the model. A running turn
    /// picks it up on its own; an idle chat needs the client to call the
    /// host's deliver-pending command, which runs a turn that starts from it.
    #[serde(rename = "turn.delivery_ready")]
    DeliveryReady { session: String },

    // --- Host round-trips ----------------------------------------------------
    /// The model asked the user structured questions (`ask_user_question`);
    /// answer via the host's answer-question command with this `id`.
    #[serde(rename = "agent.question")]
    Question {
        session: String,
        id: String,
        questions: Vec<Question>,
    },
    /// A gated tool call wants a decision; answer via the host's
    /// answer-approval command with this `id`.
    #[serde(rename = "agent.approval_request")]
    ApprovalRequest {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        session: String,
        id: String,
        kind: ApprovalKind,
        tool: String,
        command: String,
        /// The gate's risk label ("safe", "caution", "destructive", …).
        risk: String,
        reasons: Vec<String>,
        /// Human-readable description of what "always allow" would grant.
        grant_label: String,
        offer_project_grant: bool,
        offer_trash: bool,
    },
    /// Thread marker for a gated call awaiting (`pending`, empty decision) or
    /// resolved from (`resolved`, decision label) the user's approval.
    #[serde(rename = "agent.approval")]
    Approval {
        session: String,
        phase: ApprovalPhase,
        name: String,
        command: String,
        decision: String,
    },

    // --- Canvas & files ------------------------------------------------------
    /// The model produced a canvas document for the side panel.
    #[serde(rename = "agent.canvas")]
    Canvas {
        session: String,
        id: String,
        title: String,
        format: String,
        language: Option<String>,
        content: String,
        /// The workspace-relative file the document mirrors, when the model
        /// showed a project file: a client that watches files follows its
        /// edits instead of waiting for another call.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    /// The model started writing a canvas; content streams via `tool_delta`.
    #[serde(rename = "agent.canvas_writing")]
    CanvasWriting { session: String },
    /// The `open_file` tool asked the UI to show workspace-relative files.
    #[serde(rename = "agent.open_file")]
    OpenFile { session: String, paths: Vec<String> },
    #[serde(rename = "view.context")]
    ViewContext {
        session: String,
        path: Option<String>,
        text: String,
    },
    #[serde(rename = "view.open")]
    ViewOpen {
        session: String,
        view: String,
        path: Option<String>,
    },

    // --- Fleet lanes ----------------------------------------------------------
    /// A fleet of parallel subagents is spinning up; `agents` is the lane
    /// labels, in order. `fleet` names it on every later event and in
    /// `POST /v1/sessions/{id}/fleets/{fleet}/cancel` — a `wait: false` fleet
    /// can overlap another in the same session.
    #[serde(rename = "fleet.started")]
    FleetStarted {
        session: String,
        fleet: String,
        agents: Vec<String>,
        source: FleetSource,
        /// The model's id for the tool call that spawned this fleet, when one
        /// did: a client places the lanes in the thread beside that call.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call: Option<String>,
    },
    /// One lane changed state. `lane` is the lane's own id (its session id),
    /// what `POST /v1/sessions/{id}/agents/{lane}/cancel|interject` and the
    /// model's `send_to_agent` / `read_agent` take.
    #[serde(rename = "fleet.agent")]
    FleetAgent {
        session: String,
        fleet: String,
        agent: usize,
        lane: String,
        name: String,
        phase: FleetAgentPhase,
        tokens: usize,
        /// The lane's truncated reply or error (set on done/failed).
        summary: String,
    },
    /// What one lane is doing right now.
    #[serde(rename = "fleet.agent_activity")]
    FleetActivity {
        session: String,
        fleet: String,
        agent: usize,
        kind: FleetActivityKind,
        text: String,
        tokens: Option<usize>,
    },
    /// Where the turn's tree budget stands (every lane of a root turn
    /// spends from one wallet), sent whenever a lane's spend changes.
    #[serde(rename = "fleet.budget")]
    FleetBudget {
        session: String,
        fleet: String,
        tokens: u64,
        max_tokens: u64,
        requests: u32,
        max_requests: u32,
        spawns: u32,
        max_spawns: u32,
    },
    /// Every lane of `fleet` settled.
    #[serde(rename = "fleet.completed")]
    FleetCompleted { session: String, fleet: String },

    // --- Background shell tasks ------------------------------------------------
    /// The session's background tasks changed (one started, ended, or was
    /// killed); `tasks` is the whole list, so a client never has to merge.
    #[serde(rename = "tasks.changed")]
    TasksChanged {
        session: String,
        tasks: Vec<crate::dto::TaskSummary>,
    },

    // --- Media generation --------------------------------------------------------
    /// The project's media library changed (a generation was queued,
    /// progressed, finished, or failed); `items` is the whole library for
    /// `root`, newest first, so a client never has to merge.
    #[serde(rename = "media.changed")]
    MediaChanged {
        session: String,
        /// The project root the library belongs to.
        root: String,
        items: Vec<crate::dto::MediaItem>,
        /// References being uploaded for a generation (progress rows).
        #[serde(default)]
        uploads: Vec<crate::dto::MediaUpload>,
    },

    // --- Code review -----------------------------------------------------------
    /// Which pipeline step a running code review is on (and, for a fan-out
    /// step, its parallel lanes).
    #[serde(rename = "review.progress")]
    ReviewProgress {
        session: String,
        step: String,
        index: usize,
        total: usize,
        agents: Vec<String>,
        /// The combo stage running the step (`review` or `verify`) and its
        /// model. Absent when the chat has no combo.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stage: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// Streamed text from the current review step's agent.
    #[serde(rename = "review.token")]
    ReviewToken { session: String, token: String },
    /// A tool the current review step's agent invoked.
    #[serde(rename = "review.tool")]
    ReviewTool { session: String, name: String },

    // --- Live preview -----------------------------------------------------------
    /// The session's dev server changed lifecycle phase.
    #[serde(rename = "preview.status")]
    PreviewStatus {
        session: String,
        phase: PreviewPhase,
        name: String,
        command: String,
        url: Option<String>,
        port: Option<u16>,
        message: Option<String>,
    },
    /// The preview page hit a JavaScript error.
    #[serde(rename = "preview.console")]
    PreviewConsole { session: String, text: String },

    // --- Local models (app-wide, not session-scoped) ----------------------------
    /// A phase of bringing a local model online.
    #[serde(rename = "local.status")]
    LocalStatus { model: String, phase: LocalPhase },
    /// Model-download progress.
    #[serde(rename = "models.progress")]
    DownloadProgress {
        id: String,
        downloaded: u64,
        total: Option<u64>,
        fraction: Option<f64>,
    },
    /// A local model and memory: a load warned about, refused, or a running
    /// model stopped by the memory watchdog.
    #[serde(rename = "memory.notice")]
    MemoryNotice {
        level: String,
        model: String,
        message: String,
        at: i64,
        /// The apps holding the most memory, for a "quit this" offer.
        #[serde(default)]
        hogs: Vec<crate::MemoryHog>,
    },
    /// Progress pulling an on-device image model (`phase`: `runtime`,
    /// `weights`, `done`, `failed`, `cancelled`).
    #[serde(rename = "local_media.progress")]
    LocalMediaProgress {
        id: String,
        phase: String,
        #[serde(default)]
        file: Option<String>,
        done_bytes: u64,
        total_bytes: u64,
        #[serde(default)]
        error: Option<String>,
    },
}

impl ProtocolEvent {
    /// The wire tag for this event (`agent.token`, `fleet.started`, …) — the
    /// same string the `type` field serializes to.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Token { .. } => "agent.token",
            Self::Tool { .. } => "agent.tool",
            Self::Notice { .. } => "agent.notice",
            Self::ToolDelta { .. } => "agent.tool_delta",
            Self::ToolProgress { .. } => "agent.tool_progress",
            Self::Usage { .. } => "agent.usage",
            Self::Throughput { .. } => "agent.throughput",
            Self::MemoriesUsed { .. } => "agent.memories_used",
            Self::Compacted { .. } => "agent.compacted",
            Self::Retry { .. } => "agent.retry",
            Self::Compression { .. } => "agent.compression",
            Self::TurnStarted { .. } => "turn.started",
            Self::TurnCompleted { .. } => "turn.completed",
            Self::TurnFailed { .. } => "turn.failed",
            Self::StageChanged { .. } => "session.stage",
            Self::PlanMode { .. } => "session.plan_mode",
            Self::PlanReady { .. } => "plan.ready",
            Self::Interjected { .. } => "turn.interjected",
            Self::DeliveryReady { .. } => "turn.delivery_ready",
            Self::Question { .. } => "agent.question",
            Self::ApprovalRequest { .. } => "agent.approval_request",
            Self::Approval { .. } => "agent.approval",
            Self::Canvas { .. } => "agent.canvas",
            Self::CanvasWriting { .. } => "agent.canvas_writing",
            Self::OpenFile { .. } => "agent.open_file",
            Self::ViewOpen { .. } => "view.open",
            Self::ViewContext { .. } => "view.context",
            Self::FleetStarted { .. } => "fleet.started",
            Self::FleetAgent { .. } => "fleet.agent",
            Self::FleetActivity { .. } => "fleet.agent_activity",
            Self::FleetBudget { .. } => "fleet.budget",
            Self::FleetCompleted { .. } => "fleet.completed",
            Self::TasksChanged { .. } => "tasks.changed",
            Self::MediaChanged { .. } => "media.changed",
            Self::ReviewProgress { .. } => "review.progress",
            Self::ReviewToken { .. } => "review.token",
            Self::ReviewTool { .. } => "review.tool",
            Self::PreviewStatus { .. } => "preview.status",
            Self::PreviewConsole { .. } => "preview.console",
            Self::LocalStatus { .. } => "local.status",
            Self::MemoryNotice { .. } => "memory.notice",
            Self::LocalMediaProgress { .. } => "local_media.progress",
            Self::DownloadProgress { .. } => "models.progress",
        }
    }

    /// The desktop's legacy Tauri channel for this event: the tag's dot
    /// becomes `://` and underscores become hyphens (`agent.tool_delta` →
    /// `agent://tool-delta`), matching what `app/src/lib/agentEvents.ts`
    /// already listens on.
    pub fn channel(&self) -> String {
        self.kind().replacen('.', "://", 1).replace('_', "-")
    }

    /// The session this event belongs to, or `None` for app-wide events
    /// (local model status, download progress).
    pub fn session(&self) -> Option<&str> {
        match self {
            Self::Token { session, .. }
            | Self::Tool { session, .. }
            | Self::ToolDelta { session, .. }
            | Self::ToolProgress { session, .. }
            | Self::Notice { session, .. }
            | Self::Usage { session, .. }
            | Self::Throughput { session, .. }
            | Self::MemoriesUsed { session, .. }
            | Self::Compacted { session, .. }
            | Self::Retry { session, .. }
            | Self::Compression { session, .. }
            | Self::TurnStarted { session }
            | Self::TurnCompleted { session, .. }
            | Self::TurnFailed { session, .. }
            | Self::Interjected { session, .. }
            | Self::StageChanged { session, .. }
            | Self::PlanMode { session, .. }
            | Self::PlanReady { session, .. }
            | Self::DeliveryReady { session }
            | Self::Question { session, .. }
            | Self::ApprovalRequest { session, .. }
            | Self::Approval { session, .. }
            | Self::Canvas { session, .. }
            | Self::CanvasWriting { session }
            | Self::OpenFile { session, .. }
            | Self::ViewOpen { session, .. }
            | Self::ViewContext { session, .. }
            | Self::FleetStarted { session, .. }
            | Self::FleetAgent { session, .. }
            | Self::FleetActivity { session, .. }
            | Self::FleetBudget { session, .. }
            | Self::FleetCompleted { session, .. }
            | Self::TasksChanged { session, .. }
            | Self::MediaChanged { session, .. }
            | Self::ReviewProgress { session, .. }
            | Self::ReviewToken { session, .. }
            | Self::ReviewTool { session, .. }
            | Self::PreviewStatus { session, .. }
            | Self::PreviewConsole { session, .. } => Some(session),
            Self::LocalStatus { .. }
            | Self::DownloadProgress { .. }
            | Self::MemoryNotice { .. }
            | Self::LocalMediaProgress { .. } => None,
        }
    }
}
