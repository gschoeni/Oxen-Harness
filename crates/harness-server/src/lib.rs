//! The oxen-harness agent backend as an HTTP server.
//!
//! One `harness_host::SessionService` behind two surfaces any UI can consume:
//!
//! - `GET /v1/events` — a single SSE stream carrying every
//!   [`harness_protocol::ProtocolEvent`], session-tagged, with `Last-Event-ID`
//!   replay for reconnects and an optional `?session=` filter.
//! - REST routes for everything a client sends: sessions, turns, question and
//!   approval answers, model selection, attachments.
//!
//! Auth is a single bearer token (localhost, single user): `Authorization:
//! Bearer <token>` on every `/v1` route, or `?token=` for `EventSource`,
//! which can't set headers. The wire shapes are `harness-protocol`'s; the
//! tests in `tests/http.rs` pin the HTTP contract.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::IntoResponse;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use harness_host::{EventSink, SessionService, SessionServiceBuilder};
use harness_protocol::ProtocolEvent;
use serde::Deserialize;
use tokio::sync::broadcast;

/// An event with its monotonic stream id.
type Numbered = (u64, ProtocolEvent);

/// How many events the replay buffer keeps for `Last-Event-ID` reconnects.
const REPLAY_CAPACITY: usize = 4096;
/// Broadcast channel depth; a slower SSE consumer lags (skips) past this.
const CHANNEL_CAPACITY: usize = 4096;

/// The server's [`EventSink`]: every protocol event gets a monotonic id, goes
/// to all live SSE subscribers, and lands in a bounded replay buffer so a
/// reconnecting client can catch up from its `Last-Event-ID`.
pub struct BroadcastSink {
    tx: broadcast::Sender<Numbered>,
    replay: Mutex<VecDeque<Numbered>>,
    next_id: AtomicU64,
}

impl Default for BroadcastSink {
    fn default() -> Self {
        Self::new()
    }
}

impl BroadcastSink {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(CHANNEL_CAPACITY);
        Self {
            tx,
            replay: Mutex::new(VecDeque::with_capacity(REPLAY_CAPACITY)),
            next_id: AtomicU64::new(1),
        }
    }

    /// Subscribe, returning the backlog after `after_id` plus the live feed.
    fn subscribe(&self, after_id: u64) -> (Vec<Numbered>, broadcast::Receiver<Numbered>) {
        // Subscribe FIRST, then snapshot: an event arriving in between shows
        // up in both, and the id-based dedupe downstream drops the duplicate.
        let rx = self.tx.subscribe();
        let backlog = self
            .replay
            .lock()
            .expect("replay buffer poisoned")
            .iter()
            .filter(|(id, _)| *id > after_id)
            .cloned()
            .collect();
        (backlog, rx)
    }
}

impl EventSink for BroadcastSink {
    fn emit(&self, event: ProtocolEvent) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        {
            let mut replay = self.replay.lock().expect("replay buffer poisoned");
            if replay.len() == REPLAY_CAPACITY {
                replay.pop_front();
            }
            replay.push_back((id, event.clone()));
        }
        let _ = self.tx.send((id, event));
    }
}

/// Everything the routes share.
struct AppState {
    service: Arc<SessionService>,
    sink: Arc<BroadcastSink>,
    token: String,
    uploads_dir: std::path::PathBuf,
}

/// Customizes the service the server runs (tests inject a mock client and an
/// in-memory store; production passes `None` and gets the shared defaults).
pub type ConfigureFn = Box<dyn FnOnce(SessionServiceBuilder) -> SessionServiceBuilder + Send>;

pub struct ServerConfig {
    /// The bearer token every request must carry.
    pub token: String,
    /// Optional hook to customize the underlying session service.
    pub configure: Option<ConfigureFn>,
}

/// Build the axum router and its backing service. Exposed for embedding; most
/// callers use [`serve`] or [`serve_on_ephemeral_port`].
pub fn build_router(config: ServerConfig) -> Router {
    let sink = Arc::new(BroadcastSink::new());
    let mut builder = SessionService::builder(sink.clone());
    if let Some(configure) = config.configure {
        builder = configure(builder);
    }
    let service = Arc::new(builder.build());
    // Memory warnings and watchdog stops ride the event stream as
    // `memory.notice`. A router built outside a runtime (embedding) skips it.
    if let Ok(rt) = tokio::runtime::Handle::try_current() {
        let notices: Arc<dyn harness_host::EventSink> = sink.clone();
        rt.spawn(harness_host::local_media::forward_memory_notices(notices));
    }
    let uploads_dir = harness_config::paths::base_dir()
        .map(|d| d.join("uploads"))
        .unwrap_or_else(|_| std::env::temp_dir().join("oxen-harness-uploads"));
    let state = Arc::new(AppState {
        service,
        sink,
        token: config.token,
        uploads_dir,
    });

    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/events", get(events))
        .route("/v1/sessions", get(list_sessions).post(new_session))
        .route("/v1/threads", get(thread_snapshot))
        .route("/v1/sessions/{id}/seen", post(session_mark_seen))
        .route("/v1/sessions/{id}/title", post(rename_session))
        .route(
            "/v1/sessions/{id}/rewind",
            get(rewind_points).post(rewind_session),
        )
        .route("/v1/sessions/{id}/rewind/plan", get(rewind_plan))
        .route("/v1/sessions/{id}/rewind/undo", post(undo_rewind))
        .route(
            "/v1/sessions/{id}/finish",
            post(finish_session).delete(reopen_session),
        )
        .route(
            "/v1/sessions/{id}",
            get(resume_session).delete(delete_session),
        )
        .route("/v1/sessions/{id}/messages", get(session_messages))
        .route("/v1/sessions/{id}/stages", get(session_stages))
        .route("/v1/sessions/{id}/turns", post(run_turn))
        .route("/v1/sessions/{id}/turns/retry", post(retry_turn))
        .route("/v1/sessions/{id}/turns/deliver", post(deliver_pending))
        .route("/v1/sessions/{id}/interject", post(interject))
        .route("/v1/sessions/{id}/cancel", post(cancel_turn))
        .route(
            "/v1/sessions/{id}/fleets/{fleet}/cancel",
            post(cancel_fleet),
        )
        .route("/v1/sessions/{id}/agents", get(list_agents))
        .route(
            "/v1/sessions/{id}/agents/{agent}/patch",
            get(agent_patch).post(apply_agent_patch),
        )
        .route(
            "/v1/sessions/{id}/agents/{agent}/follow-up",
            post(follow_up_agent),
        )
        .route("/v1/sessions/{id}/tasks", get(list_tasks))
        .route("/v1/sessions/{id}/tasks/{task}/kill", post(kill_task))
        .route(
            "/v1/sessions/{id}/workbench/{action}",
            post(workbench_request),
        )
        .route("/v1/media", get(list_media))
        .route("/v1/media/{generation}/cancel", post(cancel_media))
        .route("/v1/media/{generation}", delete(delete_media))
        .route("/v1/media/prefs", get(media_prefs).put(set_media_prefs))
        .route("/v1/media/models", get(media_models))
        .route(
            "/v1/media/destination",
            get(media_destination).put(set_media_destination),
        )
        .route("/v1/media/namespaces", get(media_namespaces))
        .route("/v1/memory", get(memory_status))
        .route("/v1/memory/quit", post(quit_memory_hog))
        .route("/v1/local-media", get(local_media_status))
        .route("/v1/local-media/pull", post(pull_local_media))
        .route("/v1/local-media/cancel", post(cancel_local_media_pull))
        .route("/v1/local-media/remove", post(remove_local_media))
        .route(
            "/v1/sessions/{id}/agents/{agent}/cancel",
            post(cancel_agent),
        )
        .route(
            "/v1/sessions/{id}/agents/{agent}/interject",
            post(interject_agent),
        )
        .route("/v1/sessions/{id}/refresh-client", post(refresh_client))
        .route("/v1/sessions/{id}/study/profile", get(study_profile))
        .route("/v1/sessions/{id}/study/batch", post(study_batch))
        .route("/v1/sessions/{id}/study/answer", post(study_answer))
        .route("/v1/sessions/{id}/study/flag", post(study_flag))
        .route("/v1/sessions/{id}/review", post(run_review))
        .route("/v1/questions/{id}/answer", post(answer_question))
        .route("/v1/approvals/{id}/answer", post(answer_approval))
        .route("/v1/sessions/{id}/combos", get(list_combos).put(save_combo))
        .route("/v1/sessions/{id}/combos/{name}", delete(delete_combo))
        .route("/v1/sessions/{id}/combo", post(set_combo))
        .route("/v1/sessions/{id}/stage", post(set_stage))
        .route("/v1/sessions/{id}/plan-mode", post(set_plan_mode))
        .route("/v1/sessions/{id}/plan/approve", post(approve_plan))
        .route("/v1/sessions/{id}/usage", get(session_usage))
        .route("/v1/usage", get(all_usage))
        .route("/v1/model", post(set_model))
        .route("/v1/service_tier", post(set_service_tier))
        .route("/v1/models", get(list_models))
        .route("/v1/connection", get(get_connection).put(put_connection))
        .route("/v1/connection/top-up", get(get_top_up_url))
        .route("/v1/attachments", post(upload_attachment))
        .with_state(state)
}

/// A running server bound to a concrete address.
pub struct ServerHandle {
    addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl ServerHandle {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Serve on `addr`, returning once bound. The server runs until the handle
/// drops.
pub async fn serve(addr: SocketAddr, config: ServerConfig) -> Result<ServerHandle, String> {
    let router = build_router(config);
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("could not bind {addr}: {e}"))?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok(ServerHandle { addr, task })
}

/// Serve on 127.0.0.1 with an OS-assigned port (tests, embedding).
pub async fn serve_on_ephemeral_port(config: ServerConfig) -> Result<ServerHandle, String> {
    serve(([127, 0, 0, 1], 0).into(), config).await
}

// --- Auth --------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct AuthQuery {
    token: Option<String>,
    session: Option<String>,
}

/// Check the bearer token (header, or `?token=` for EventSource).
fn authorize(
    state: &AppState,
    headers: &HeaderMap,
    query_token: Option<&str>,
) -> Result<(), ApiError> {
    let header_token = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    if header_token == Some(state.token.as_str()) || query_token == Some(state.token.as_str()) {
        return Ok(());
    }
    Err(ApiError(
        StatusCode::UNAUTHORIZED,
        "missing or invalid bearer token".into(),
    ))
}

/// An error a route returns: status + plain message, serialized as
/// `{"error": …}` so clients have one failure shape.
struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

impl From<String> for ApiError {
    fn from(message: String) -> Self {
        ApiError(StatusCode::BAD_REQUEST, message)
    }
}

type ApiResult<T> = Result<T, ApiError>;

// --- Routes --------------------------------------------------------------------

async fn health(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&state, &headers, None)?;
    Ok(Json(serde_json::json!({
        "status": "ok",
        "protocol": "v1",
    })))
}

/// The SSE protocol-event stream: every session's events (or one session's,
/// with `?session=`), with `Last-Event-ID` replay on reconnect.
async fn events(
    State(state): State<Arc<AppState>>,
    Query(query): Query<AuthQuery>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    authorize(&state, &headers, query.token.as_deref())?;
    // `Last-Event-ID` (set by EventSource on reconnect) replays everything the
    // client missed; a fresh connection without it starts live-only.
    let after_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(u64::MAX);
    let (backlog, rx) = state.sink.subscribe(after_id);
    let stream = event_stream(backlog, rx, query.session);
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

/// The subscription as an SSE event stream: backlog first, then the live
/// feed, deduped by id and filtered by session. Runs as a forwarding task so
/// the broadcast receiver's lag handling stays plain `async` code.
fn event_stream(
    backlog: Vec<Numbered>,
    mut rx: broadcast::Receiver<Numbered>,
    session_filter: Option<String>,
) -> impl futures_core::Stream<Item = Result<Event, std::convert::Infallible>> {
    use tokio_stream::StreamExt;

    let (tx, out) = tokio::sync::mpsc::channel::<Event>(64);
    tokio::spawn(async move {
        let wanted = |event: &ProtocolEvent| match (&session_filter, event.session()) {
            (Some(filter), Some(session)) => filter == session,
            // App-wide events (local model status, downloads) go to everyone.
            (_, None) => true,
            (None, Some(_)) => true,
        };
        let mut last_sent = 0u64;
        for (id, event) in backlog {
            if wanted(&event) && tx.send(sse_event(id, &event)).await.is_err() {
                return;
            }
            last_sent = id;
        }
        loop {
            match rx.recv().await {
                Ok((id, event)) => {
                    // The subscribe-then-snapshot order means an event can
                    // arrive on both paths; the id dedupes it.
                    if id <= last_sent {
                        continue;
                    }
                    last_sent = id;
                    if wanted(&event) && tx.send(sse_event(id, &event)).await.is_err() {
                        return;
                    }
                }
                // Lagged: this client missed events mid-stream; it can
                // reconnect with Last-Event-ID to replay. Keep going live.
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    });
    tokio_stream::wrappers::ReceiverStream::new(out).map(Ok)
}

fn sse_event(id: u64, event: &ProtocolEvent) -> Event {
    let data = serde_json::to_string(event).unwrap_or_else(|_| "{}".into());
    Event::default().id(id.to_string()).data(data)
}

async fn list_sessions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<Vec<harness_store::SessionSummary>>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.list_sessions()?))
}

async fn new_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<harness_protocol::SessionInfo>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.new_session().await?))
}

/// Every native thread with derived status, plus the in-flight session ids.
async fn thread_snapshot(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<harness_protocol::ThreadSnapshot>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.thread_snapshot().await?))
}

/// Record that the user just looked at one thread; returns the new mark.
async fn session_mark_seen(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<i64>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.mark_session_seen(&id)?))
}

/// Name a chat; a blank name lets it title itself by its first message again.
async fn rename_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(request): Json<harness_protocol::RenameRequest>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers, None)?;
    state.service.rename_session(&id, &request.title)?;
    Ok(StatusCode::OK)
}

/// The messages a chat can be rewound to just before.
async fn rewind_points(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<harness_protocol::RewindPoint>>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.rewind_points(&id)?))
}

#[derive(serde::Deserialize)]
struct RewindPlanQuery {
    turn_seq: i64,
}

/// What rewinding to `?turn_seq=` would do to the project's files.
async fn rewind_plan(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<RewindPlanQuery>,
) -> ApiResult<Json<harness_protocol::RewindPlan>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.rewind_plan(&id, query.turn_seq).await?))
}

/// Rewind a chat to just before a message; answers with the fork to open.
async fn rewind_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(request): Json<harness_protocol::RewindRequest>,
) -> ApiResult<Json<harness_protocol::RewindOutcome>> {
    authorize(&state, &headers, None)?;
    Ok(Json(
        state
            .service
            .rewind_session(&id, request.turn_seq, request.restore_files)
            .await?,
    ))
}

/// Return the files a rewind restored to how they were before it.
async fn undo_rewind(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(request): Json<harness_protocol::RewindUndoRequest>,
) -> ApiResult<Json<Vec<harness_protocol::RewindFileChange>>> {
    authorize(&state, &headers, None)?;
    Ok(Json(
        state
            .service
            .undo_rewind_files(&id, &request.undo_token)
            .await?,
    ))
}

/// Mark a thread finished; returns the recorded unix time.
async fn finish_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<i64>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.finish_session(&id).await?))
}

/// Reopen a finished thread.
async fn reopen_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers, None)?;
    state.service.reopen_session(&id)?;
    Ok(StatusCode::OK)
}

async fn resume_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<harness_protocol::SessionView>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.resume_session(&id).await?))
}

async fn delete_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers, None)?;
    state.service.delete_session(&id).await?;
    Ok(StatusCode::OK)
}

async fn session_messages(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<serde_json::Value>>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.session_messages(&id)?))
}

async fn session_stages(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<harness_protocol::StageRun>>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.session_stages(&id)?))
}

async fn run_turn(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(request): Json<harness_protocol::TurnRequest>,
) -> ApiResult<Json<harness_protocol::TurnResponse>> {
    authorize(&state, &headers, None)?;
    let text = state
        .service
        .run_turn(&id, request.prompt, request.attachments)
        .await?;
    Ok(Json(harness_protocol::TurnResponse { text }))
}

async fn retry_turn(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<harness_protocol::TurnResponse>> {
    authorize(&state, &headers, None)?;
    let text = state.service.retry_turn(&id).await?;
    Ok(Json(harness_protocol::TurnResponse { text }))
}

async fn deliver_pending(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Option<harness_protocol::TurnResponse>>> {
    authorize(&state, &headers, None)?;
    let text = state.service.deliver_pending(&id).await?;
    Ok(Json(
        text.map(|text| harness_protocol::TurnResponse { text }),
    ))
}

async fn interject(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(request): Json<harness_protocol::InterjectRequest>,
) -> ApiResult<Json<harness_protocol::InterjectResponse>> {
    authorize(&state, &headers, None)?;
    let accepted = state.service.interject(&id, request.text).await;
    Ok(Json(harness_protocol::InterjectResponse { accepted }))
}

async fn cancel_turn(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers, None)?;
    state.service.cancel_turn(&id).await;
    Ok(StatusCode::OK)
}

/// Stop one `spawn_agents` fleet (named on its `fleet.started` event) without
/// ending the turn; 404 once it has ended.
async fn cancel_fleet(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((id, fleet)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers, None)?;
    if state.service.cancel_fleet(&id, &fleet) {
        Ok(StatusCode::OK)
    } else {
        Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("no fleet {fleet} is running in session {id}"),
        ))
    }
}

/// The session's background shell tasks, running and ended.
async fn list_tasks(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<harness_protocol::TaskSummary>>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.list_tasks(&id).await))
}

#[derive(Deserialize)]
struct MediaQuery {
    /// The project root whose library to read.
    root: Option<String>,
    /// `image` or `video`, for the models listing.
    kind: Option<String>,
    /// Refetch the models listing from the hub instead of the day-long cache.
    #[serde(default)]
    refresh: bool,
}

/// The project's media library (generations and in-flight jobs), newest
/// first — the cold-load counterpart of `media.changed`.
async fn list_media(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<MediaQuery>,
) -> ApiResult<Json<Vec<harness_protocol::MediaItem>>> {
    authorize(&state, &headers, None)?;
    let root = match query.root {
        Some(root) => std::path::PathBuf::from(root),
        None => state.service.active_root().await,
    };
    Ok(Json(state.service.list_media(&root)))
}

/// Where the project's generations go on the hub (`?root=`, defaulting to
/// the active project).
async fn media_destination(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<MediaQuery>,
) -> ApiResult<Json<harness_protocol::MediaDestination>> {
    authorize(&state, &headers, None)?;
    let root = match query.root {
        Some(root) => std::path::PathBuf::from(root),
        None => state.service.active_root().await,
    };
    Ok(Json(state.service.media_destination(&root).await))
}

/// `{"root": "/path", "repo": "ns/name"}`; a null `repo` clears the
/// project's choice.
#[derive(Deserialize)]
struct SetMediaDestination {
    root: Option<String>,
    repo: Option<String>,
}

/// Point the project's generations at a hub repository the key can write
/// to (checked against the hub first), or clear the choice.
async fn set_media_destination(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<SetMediaDestination>,
) -> ApiResult<Json<harness_protocol::MediaDestination>> {
    authorize(&state, &headers, None)?;
    let root = match body.root {
        Some(root) => std::path::PathBuf::from(root),
        None => state.service.active_root().await,
    };
    Ok(Json(
        state
            .service
            .set_media_destination(&root, body.repo.as_deref())
            .await?,
    ))
}

/// The namespaces and repositories the key can send generations to.
async fn media_namespaces(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<Vec<harness_protocol::MediaNamespace>>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.media_namespaces().await?))
}

/// Cancel an in-flight generation by its hub id.
async fn cancel_media(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(generation): Path<String>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers, None)?;
    state.service.cancel_media(&generation).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_media(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(generation): Path<String>,
    Query(query): Query<MediaQuery>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers, None)?;
    let root = match query.root {
        Some(root) => std::path::PathBuf::from(root),
        None => state.service.active_root().await,
    };
    state.service.delete_media(&root, &generation)?;
    Ok(StatusCode::NO_CONTENT)
}

/// The media preferences (default models, output folder, spend limits).
async fn media_prefs(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<harness_runtime::media::MediaPrefs>> {
    authorize(&state, &headers, None)?;
    Ok(Json(harness_runtime::media::load()))
}

/// Replace the media preferences; applies to newly built (or resumed) agents.
async fn set_media_prefs(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(prefs): Json<harness_runtime::media::MediaPrefs>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers, None)?;
    harness_runtime::media::save(&prefs).map_err(|e| e.to_string())?;
    Ok(StatusCode::NO_CONTENT)
}

/// The hub's image/video models for pickers (`?kind=image|video`,
/// `&refresh=true` to bypass the cache).
async fn media_models(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<MediaQuery>,
) -> ApiResult<Json<Vec<harness_protocol::MediaModelSummary>>> {
    authorize(&state, &headers, None)?;
    Ok(Json(
        state
            .service
            .media_models(query.kind.as_deref(), query.refresh)
            .await?,
    ))
}

/// System memory, this host's local model servers, the last memory notice.
async fn memory_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<harness_protocol::MemoryStatus>> {
    authorize(&state, &headers, None)?;
    let status = tokio::task::spawn_blocking(harness_host::local_media::memory_status)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Json(status))
}

/// `{"name": "Docker"}` — one of the apps a memory notice named.
#[derive(Deserialize)]
struct MemoryHogName {
    name: String,
}

/// Quit an app a memory notice named, to free memory; answers the bytes it
/// held.
async fn quit_memory_hog(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<MemoryHogName>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&state, &headers, None)?;
    let freed =
        tokio::task::spawn_blocking(move || harness_host::local_media::quit_memory_hog(&body.name))
            .await
            .map_err(|e| e.to_string())??;
    Ok(Json(serde_json::json!({ "freed_bytes": freed })))
}

/// The on-device image models, their engine, and free disk.
async fn local_media_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<harness_protocol::LocalMediaStatus>> {
    authorize(&state, &headers, None)?;
    let status = tokio::task::spawn_blocking(harness_host::local_media::local_media_status)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Json(status))
}

/// `{"id": "local/…"}` — the model a local-media action is about. (Ids hold
/// a slash, so they travel in the body rather than the path.)
#[derive(Deserialize)]
struct LocalMediaId {
    id: String,
}

/// Download an image model; progress streams as `local_media.progress`.
/// Answers when the download ends.
async fn pull_local_media(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<LocalMediaId>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers, None)?;
    let sink: Arc<dyn harness_host::EventSink> = state.sink.clone();
    harness_host::local_media::pull_local_media(sink, &body.id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn cancel_local_media_pull(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<LocalMediaId>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers, None)?;
    harness_host::local_media::cancel_local_media_pull(&body.id);
    Ok(StatusCode::NO_CONTENT)
}

/// Delete an image model's weights; answers the bytes freed.
async fn remove_local_media(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<LocalMediaId>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&state, &headers, None)?;
    let freed = tokio::task::spawn_blocking(move || {
        harness_host::local_media::remove_local_media(&body.id)
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(Json(serde_json::json!({ "freed_bytes": freed })))
}

/// Kill one background task (its whole process group); 404 when unknown.
async fn kill_task(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((id, task)): Path<(String, u64)>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers, None)?;
    state
        .service
        .kill_task(&id, task)
        .await
        .map(|_| StatusCode::OK)
        .map_err(|e| ApiError(StatusCode::NOT_FOUND, e))
}

/// Every subagent lane of a session, running and finished.
async fn list_agents(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<harness_protocol::AgentSummary>>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.list_agents(&id)?))
}

/// Stop one running lane; 404 once it has ended.
async fn cancel_agent(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((id, agent)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers, None)?;
    if state.service.cancel_lane(&id, &agent) {
        Ok(StatusCode::OK)
    } else {
        Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("no agent {agent} is running in session {id}"),
        ))
    }
}

/// Steer one running lane (see `POST …/interject` for the turn itself).
async fn interject_agent(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((id, agent)): Path<(String, String)>,
    Json(request): Json<harness_protocol::InterjectRequest>,
) -> ApiResult<Json<harness_protocol::InterjectResponse>> {
    authorize(&state, &headers, None)?;
    let accepted = state.service.interject_lane(&id, &agent, request.text);
    Ok(Json(harness_protocol::InterjectResponse { accepted }))
}

async fn refresh_client(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers, None)?;
    state.service.refresh_client(&id).await?;
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct ReviewRequest {
    #[serde(default)]
    base_branch: Option<String>,
}

async fn run_review(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(request): Json<ReviewRequest>,
) -> ApiResult<Json<harness_protocol::ReviewResult>> {
    authorize(&state, &headers, None)?;
    Ok(Json(
        state
            .service
            .run_code_review(&id, request.base_branch)
            .await?,
    ))
}

/// The study game's profile for the session's project: understanding level
/// and mastery per territory.
async fn study_profile(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<harness_protocol::StudyProfile>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.study_profile(&id)?))
}

/// A batch of study questions for a mode (cached where possible, the rest
/// written by the study model).
async fn study_batch(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(request): Json<harness_protocol::StudyBatchRequest>,
) -> ApiResult<Json<harness_protocol::StudyBatch>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.study_batch(&id, request).await?))
}

/// Grade a study answer and record it; returns the grade and the updated
/// profile.
async fn study_answer(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(request): Json<harness_protocol::StudyAnswerRequest>,
) -> ApiResult<Json<harness_protocol::StudyAnswerResult>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.study_answer(&id, request).await?))
}

/// Retire a study question the player marked wrong; its answers are struck
/// from the record. Returns the updated profile.
async fn study_flag(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(request): Json<harness_protocol::StudyFlagRequest>,
) -> ApiResult<Json<harness_protocol::StudyProfile>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.study_flag(&id, request)?))
}

#[derive(Deserialize)]
struct AnswerQuestionRequest {
    answers: Vec<harness_protocol::QuestionAnswer>,
}

async fn answer_question(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(request): Json<AnswerQuestionRequest>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers, None)?;
    state.service.answer_question(&id, request.answers);
    Ok(StatusCode::OK)
}

async fn answer_approval(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(answer): Json<harness_protocol::ApprovalAnswer>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers, None)?;
    state.service.answer_approval(&id, answer);
    Ok(StatusCode::OK)
}

#[derive(Deserialize)]
struct SetModelRequest {
    model: String,
    /// The chat to switch; the current chat when absent.
    #[serde(default)]
    session: Option<String>,
}

async fn set_model(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<SetModelRequest>,
) -> ApiResult<Json<harness_protocol::SessionInfo>> {
    authorize(&state, &headers, None)?;
    let info = match &request.session {
        Some(session) => {
            state
                .service
                .set_session_model(session, &request.model)
                .await?
        }
        None => state.service.set_model(&request.model).await?,
    };
    Ok(Json(info))
}

type ComboEntries = Vec<harness_runtime::combos::Entry>;

#[derive(Deserialize)]
struct ComboScope {
    /// Where the combo is saved: `user` (the default) or `project`.
    #[serde(default)]
    scope: Option<harness_runtime::combos::Scope>,
}

impl ComboScope {
    fn or_user(&self) -> harness_runtime::combos::Scope {
        self.scope.unwrap_or(harness_runtime::combos::Scope::User)
    }
}

/// The combos a chat can pick: the user's, then its project's.
async fn list_combos(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<ComboEntries>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.combos(&id)?))
}

#[derive(Deserialize)]
struct SaveComboRequest {
    #[serde(default)]
    scope: Option<harness_runtime::combos::Scope>,
    combo: harness_runtime::combos::Combo,
}

async fn save_combo(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(request): Json<SaveComboRequest>,
) -> ApiResult<Json<ComboEntries>> {
    authorize(&state, &headers, None)?;
    let scope = ComboScope {
        scope: request.scope,
    }
    .or_user();
    Ok(Json(state.service.save_combo(
        &id,
        scope,
        &request.combo,
    )?))
}

async fn delete_combo(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((id, name)): Path<(String, String)>,
    Query(scope): Query<ComboScope>,
) -> ApiResult<Json<ComboEntries>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.delete_combo(
        &id,
        scope.or_user(),
        &name,
    )?))
}

#[derive(Deserialize)]
struct SetComboRequest {
    /// A saved combo's name.
    #[serde(default)]
    name: Option<String>,
    /// A combo to run without saving it.
    #[serde(default)]
    combo: Option<harness_runtime::combos::Combo>,
}

/// Put a chat on a combo (`name` or an unsaved `combo`), or take it off
/// one (neither).
async fn set_combo(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(request): Json<SetComboRequest>,
) -> ApiResult<Json<harness_protocol::SessionInfo>> {
    authorize(&state, &headers, None)?;
    let choice = match (request.combo, request.name) {
        (Some(combo), _) => harness_host::combo::ComboChoice::Inline(combo),
        (None, Some(name)) => harness_host::combo::ComboChoice::Saved(name),
        (None, None) => harness_host::combo::ComboChoice::Off,
    };
    Ok(Json(state.service.set_session_combo(&id, choice).await?))
}

#[derive(Deserialize)]
struct SetStageRequest {
    stage: String,
}

async fn set_stage(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(request): Json<SetStageRequest>,
) -> ApiResult<Json<harness_protocol::SessionInfo>> {
    authorize(&state, &headers, None)?;
    Ok(Json(
        state.service.set_session_stage(&id, &request.stage).await?,
    ))
}

#[derive(Deserialize)]
struct PlanModeRequest {
    on: bool,
}

async fn set_plan_mode(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(request): Json<PlanModeRequest>,
) -> ApiResult<Json<harness_protocol::SessionInfo>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.set_plan_mode(&id, request.on).await?))
}

#[derive(Deserialize, Default)]
struct ApprovePlanRequest {
    /// The plan to approve, a file in the chat's plans directory (relative
    /// to the workspace); the newest when absent.
    #[serde(default)]
    path: Option<String>,
    /// The plan text the user was shown. When given, approval is refused if
    /// the file has changed since (and `plan.ready` is sent again).
    #[serde(default)]
    text: Option<String>,
}

/// Approve a chat's plan. The reply's `prompt` is what to send as the next
/// turn.
async fn approve_plan(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    request: Option<Json<ApprovePlanRequest>>,
) -> ApiResult<Json<harness_protocol::ApprovedPlan>> {
    authorize(&state, &headers, None)?;
    let request = request.map(|Json(r)| r).unwrap_or_default();
    Ok(Json(
        state
            .service
            .approve_plan(&id, request.path.as_deref(), request.text.as_deref())
            .await?,
    ))
}

#[derive(Deserialize)]
struct UsageQuery {
    /// `stage` (the default for one chat), `model`, `combo`, `session`,
    /// `day` or `kind`.
    #[serde(default)]
    by: Option<String>,
}

/// What one chat and its subagents spent, by combo stage unless asked
/// otherwise.
async fn session_usage(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<UsageQuery>,
) -> ApiResult<Json<harness_protocol::UsageReport>> {
    authorize(&state, &headers, None)?;
    let by = query.by.as_deref().unwrap_or("stage");
    Ok(Json(state.service.usage_report(Some(&id), by)?))
}

/// Everything on record, by model unless asked otherwise.
async fn all_usage(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<UsageQuery>,
) -> ApiResult<Json<harness_protocol::UsageReport>> {
    authorize(&state, &headers, None)?;
    let by = query.by.as_deref().unwrap_or("model");
    Ok(Json(state.service.usage_report(None, by)?))
}

#[derive(Deserialize)]
struct SetServiceTierRequest {
    session: String,
    /// The tier to run on (e.g. `ultrafast`); absent or null for the default.
    #[serde(default)]
    tier: Option<String>,
}

async fn set_service_tier(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<SetServiceTierRequest>,
) -> ApiResult<Json<harness_protocol::SessionInfo>> {
    authorize(&state, &headers, None)?;
    let info = state
        .service
        .set_session_service_tier(&request.session, request.tier.as_deref())
        .await?;
    Ok(Json(info))
}

async fn list_models(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<Vec<harness_runtime::models::CloudModel>>> {
    authorize(&state, &headers, None)?;
    Ok(Json(harness_runtime::models::catalog()))
}

async fn get_connection(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<harness_runtime::connection::ConnectionView>> {
    authorize(&state, &headers, None)?;
    Ok(Json(harness_runtime::connection::view()))
}

/// Where to add credits for the connected account.
async fn get_top_up_url(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Json<Option<String>>> {
    authorize(&state, &headers, None)?;
    let base_url = harness_runtime::connection::base_url();
    Ok(Json(harness_runtime::credits::top_up_url(&base_url).await))
}

#[derive(Deserialize)]
struct ConnectionRequest {
    #[serde(default)]
    host: String,
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    brave_api_key: String,
}

async fn put_connection(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<ConnectionRequest>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers, None)?;
    harness_runtime::connection::save(&request.host, &request.api_key, &request.brave_api_key)
        .map_err(|e| e.to_string())?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct UploadQuery {
    #[serde(default)]
    filename: Option<String>,
}

/// Accept raw attachment bytes and stash them server-side; the returned path
/// goes into a later turn's `attachments`.
async fn upload_attachment(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<UploadQuery>,
    body: axum::body::Bytes,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&state, &headers, None)?;
    let filename = sanitize_filename(query.filename.as_deref().unwrap_or("attachment.bin"));
    std::fs::create_dir_all(&state.uploads_dir)
        .map_err(|e| format!("could not create uploads dir: {e}"))?;
    let unique = format!(
        "{:x}-{filename}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let path = state.uploads_dir.join(unique);
    std::fs::write(&path, &body).map_err(|e| format!("could not save attachment: {e}"))?;
    Ok(Json(serde_json::json!({
        "path": path.display().to_string(),
        "bytes": body.len(),
    })))
}

/// Keep only the basename and safe characters — an uploaded filename must
/// never traverse out of the uploads directory.
fn sanitize_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("attachment.bin");
    let safe: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    if safe.is_empty() {
        "attachment.bin".into()
    } else {
        safe
    }
}

async fn agent_patch(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((id, agent)): Path<(String, String)>,
) -> ApiResult<Json<String>> {
    authorize(&state, &headers, None)?;
    Ok(Json(state.service.agent_patch(&id, &agent)?))
}
async fn apply_agent_patch(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((id, agent)): Path<(String, String)>,
    Json(patch): Json<String>,
) -> ApiResult<StatusCode> {
    authorize(&state, &headers, None)?;
    state.service.apply_agent_patch(&id, &agent, &patch).await?;
    Ok(StatusCode::OK)
}
async fn follow_up_agent(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((id, agent)): Path<(String, String)>,
    Json(request): Json<harness_protocol::InterjectRequest>,
) -> ApiResult<Json<String>> {
    authorize(&state, &headers, None)?;
    Ok(Json(
        state
            .service
            .follow_up_agent(&id, &agent, &request.text)
            .await?,
    ))
}

async fn workbench_request(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((session, action)): Path<(String, String)>,
    Json(payload): Json<serde_json::Value>,
) -> ApiResult<Json<serde_json::Value>> {
    authorize(&state, &headers, None)?;
    Ok(Json(
        state
            .service
            .workbench_request(&session, &action, payload)
            .await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::sanitize_filename;

    #[test]
    fn uploaded_filenames_cannot_traverse() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename("..\\..\\boot.ini"), "boot.ini");
        assert_eq!(sanitize_filename("note.txt"), "note.txt");
        assert_eq!(sanitize_filename("we ird$/na me.png"), "name.png");
        assert_eq!(sanitize_filename("///"), "attachment.bin");
    }
}
