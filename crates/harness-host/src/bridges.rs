//! The host↔agent bridges, generic over [`EventSink`]: the agent-side
//! capabilities that need a client surface (`ask_user_question`, `canvas`,
//! `open_file`, `spawn_agents` lanes, permission approvals) implemented as
//! protocol-event emitters plus id-keyed oneshot round-trips — and the inert
//! `Null*` stand-ins a settings/listing registry uses when it only reads
//! names/descriptions/schemas and must never block on a real bridge.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use harness_agent::fleet::FleetEvent;
use harness_agent::AgentEvent;
use harness_preview::console::ConsoleLine;
use harness_preview::{PreviewLens, PreviewSink, PreviewStatus};
use harness_protocol::ProtocolEvent;
use harness_tools::{CanvasDoc, CanvasSink, Question, QuestionAnswer, QuestionAsker, ToolError};
use tokio_util::sync::CancellationToken;

use crate::{translate, EventSink, PendingApprovals, PendingQuestions};

/// Bridges the agent's `ask_user_question` tool to the client: emits an
/// `agent.question` event and parks until the host's answer-question command
/// delivers the user's selection (or the entry is dropped → no answer).
pub struct HostAsker {
    pub sink: Arc<dyn EventSink>,
    pub session: String,
    pub pending: PendingQuestions,
}

#[async_trait]
impl QuestionAsker for HostAsker {
    async fn ask(&self, questions: &[Question]) -> Result<Option<Vec<QuestionAnswer>>, ToolError> {
        let (id, rx) = self.pending.register("q", &self.session);
        let request = ProtocolEvent::Question {
            session: self.session.clone(),
            id: id.clone(),
            questions: questions.iter().map(translate::question).collect(),
        };
        // Remembered before it goes out, so a client that reconnects while
        // we wait can be handed the same question (see `SessionView::pending`).
        self.pending.announce(&id, request.clone());
        self.sink.emit(request);
        match rx.await {
            Ok(answers) => Ok(Some(answers)),
            Err(_) => {
                self.pending.forget(&id);
                Ok(None)
            }
        }
    }
}

/// Bridges the permission gate's approval prompts to the client: emits an
/// `agent.approval_request` event and parks until the host's answer-approval
/// command delivers the decision. A dropped entry (chat evicted, client gone)
/// reads as "no interactive user" and the gate declines the command.
pub struct HostApprover {
    pub sink: Arc<dyn EventSink>,
    pub session: String,
    pub pending: PendingApprovals,
}

#[async_trait]
impl harness_permissions::CommandApprover for HostApprover {
    async fn approve(
        &self,
        request: &harness_permissions::ApprovalRequest,
    ) -> Result<Option<harness_permissions::ApprovalDecision>, String> {
        let (id, rx) = self.pending.register("a", &self.session);
        let event = ProtocolEvent::ApprovalRequest {
            call_id: request.call_id.clone(),
            session: self.session.clone(),
            id: id.clone(),
            kind: translate::approval_kind(request.kind),
            tool: request.tool.clone(),
            command: request.command.clone(),
            risk: request.risk.label().to_string(),
            reasons: request.reasons.clone(),
            grant_label: request.grant_label.clone(),
            offer_project_grant: request.offer_project_grant,
            offer_trash: request.offer_trash,
        };
        self.pending.announce(&id, event.clone());
        self.sink.emit(event);
        match rx.await {
            Ok(answer) => Ok(Some(translate::approval_decision(answer))),
            Err(_) => {
                self.pending.forget(&id);
                Ok(None)
            }
        }
    }
}

/// Bridges the agent's `canvas` tool to the client's side panel. One sink per
/// agent, so it carries that agent's session id.
pub struct HostCanvasSink {
    pub root: std::path::PathBuf,
    pub sink: Arc<dyn EventSink>,
    pub session: String,
}

#[async_trait]
impl CanvasSink for HostCanvasSink {
    async fn show(&self, doc: &CanvasDoc) -> Result<Option<String>, ToolError> {
        let docs = harness_runtime::documents::Documents::new(&self.root)
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        let key = harness_runtime::documents::revision_of(
            format!("{}:{}", self.session, doc.id).as_bytes(),
        );
        let path = format!(".oxen-harness/canvas/{key}.canvas.json");
        let before = match docs.read(&path) {
            Ok(doc) => Some(doc),
            Err(harness_runtime::documents::DocumentError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                None
            }
            Err(e) => return Err(ToolError::Execution(e.to_string())),
        };
        let content =
            serde_json::to_string_pretty(doc).map_err(|e| ToolError::Execution(e.to_string()))?;
        docs.save(
            &path,
            &content,
            before.as_ref().map(|d| d.revision.as_str()),
        )
        .await
        .map_err(|e| ToolError::Execution(e.to_string()))?;
        self.sink.emit(ProtocolEvent::Canvas {
            session: self.session.clone(),
            id: doc.id.clone(),
            title: doc.title.clone(),
            format: doc.format.clone(),
            language: doc.language.clone(),
            content: doc.content.clone(),
            path: doc.path.clone(),
        });
        self.sink.emit(ProtocolEvent::ViewOpen {
            session: self.session.clone(),
            view: "canvas".into(),
            path: Some(path.clone()),
        });
        Ok(Some(format!(
            "Saved to {path}. Edit this JSON file to update the canvas."
        )))
    }
}

/// Bridges the agent's `open_file` tool to the client's editor/viewer surface.
pub struct HostViewerSink {
    pub sink: Arc<dyn EventSink>,
    pub session: String,
}

#[async_trait]
impl harness_tools::ViewerSink for HostViewerSink {
    async fn open(&self, view: &harness_tools::FileView) -> Result<Option<String>, ToolError> {
        self.sink.emit(ProtocolEvent::OpenFile {
            session: self.session.clone(),
            paths: view.paths.clone(),
        });
        Ok(None)
    }
}

/// Coalesces the token slice of fleet lane events before they hit the wire:
/// N parallel agents each streaming tokens is N × dozens of events per second,
/// and every one is an IPC hop plus a client render. Tokens buffer per lane,
/// flushing at [`crate::service::STREAM_BATCH_BYTES`], at
/// [`crate::service::STREAM_BATCH_MAX_AGE`] (so a slow-trickling lane still
/// reads as alive), or before any other event from the same lane — within-lane
/// ordering is what matters; lanes are mutually independent. The lanes panel
/// renders a rolling tail by pure concatenation, so coalescing is lossless.
pub(crate) struct FleetActivityBatch {
    sink: Arc<dyn EventSink>,
    session: String,
    /// Buffers keyed by (fleet, lane): two fleets overlapping in one session
    /// must not merge their lane-0 streams.
    lanes: StdMutex<HashMap<(String, usize), LaneRun>>,
}

/// One lane's buffered tokens, stamped with when the run started.
struct LaneRun {
    text: String,
    since: std::time::Instant,
}

impl FleetActivityBatch {
    pub(crate) fn new(sink: Arc<dyn EventSink>, session: String) -> Self {
        Self {
            sink,
            session,
            lanes: StdMutex::new(HashMap::new()),
        }
    }

    /// Route one lane event of `fleet`: tokens coalesce, everything else
    /// flushes its lane and forwards through the usual translation.
    pub(crate) fn forward(&self, fleet: &str, event: &FleetEvent) {
        match event {
            FleetEvent::Agent {
                index,
                event: agent_event,
            } => {
                if let AgentEvent::Token(t) = agent_event.as_ref() {
                    let key = (fleet.to_string(), *index);
                    let ready = {
                        let mut lanes = self.lanes.lock().expect("fleet batch poisoned");
                        let run = lanes.entry(key.clone()).or_insert_with(|| LaneRun {
                            text: String::new(),
                            since: std::time::Instant::now(),
                        });
                        run.text.push_str(t);
                        (run.text.len() >= crate::service::STREAM_BATCH_BYTES
                            || run.since.elapsed() >= crate::service::STREAM_BATCH_MAX_AGE)
                            .then(|| lanes.remove(&key))
                            .flatten()
                    };
                    if let Some(run) = ready {
                        self.emit(fleet, *index, run.text);
                    }
                    return;
                }
                self.flush_lane(fleet, *index);
            }
            FleetEvent::TaskStarted { index, .. } | FleetEvent::TaskCompleted { index, .. } => {
                self.flush_lane(fleet, *index);
            }
            // A budget reading orders after nothing in particular.
            FleetEvent::Budget { .. } => {}
        }
        if let Some(event) = translate::fleet_event(&self.session, fleet, event) {
            self.sink.emit(event);
        }
    }

    fn flush_lane(&self, fleet: &str, index: usize) {
        let buffered = self
            .lanes
            .lock()
            .expect("fleet batch poisoned")
            .remove(&(fleet.to_string(), index));
        if let Some(run) = buffered {
            self.emit(fleet, index, run.text);
        }
    }

    /// Ship every buffered run of `fleet` (its lanes are settling).
    pub(crate) fn flush_fleet(&self, fleet: &str) {
        let runs: Vec<(usize, LaneRun)> = {
            let mut lanes = self.lanes.lock().expect("fleet batch poisoned");
            let keys: Vec<_> = lanes.keys().filter(|(f, _)| f == fleet).cloned().collect();
            keys.into_iter()
                .filter_map(|key| lanes.remove(&key).map(|run| (key.1, run)))
                .collect()
        };
        for (index, run) in runs {
            self.emit(fleet, index, run.text);
        }
    }

    pub(crate) fn flush_all(&self) {
        let lanes = std::mem::take(&mut *self.lanes.lock().expect("fleet batch poisoned"));
        for ((fleet, index), run) in lanes {
            self.emit(&fleet, index, run.text);
        }
    }

    fn emit(&self, fleet: &str, index: usize, text: String) {
        if text.is_empty() {
            return;
        }
        // One FleetEvent→ProtocolEvent mapping: a coalesced run rides through
        // `translate` as a synthetic token event, exactly like the unbatched
        // path, so the two encodings can't drift on the wire format.
        let event = FleetEvent::Agent {
            index,
            event: Arc::new(AgentEvent::Token(text)),
        };
        if let Some(event) = translate::fleet_event(&self.session, fleet, &event) {
            self.sink.emit(event);
        }
    }
}

/// The stop signals of every fleet in flight, keyed by (session, fleet id) —
/// what `SessionService::cancel_fleet` fires. Shared between the service and
/// each session's `HostFleetSink`, which registers a fleet's token when it
/// starts and drops it when it ends.
pub type FleetCancels = Arc<StdMutex<HashMap<(String, String), CancellationToken>>>;

/// Bridges a `spawn_agents` fleet (run by the model from inside a turn) to the
/// client's lanes panel, emitting the same `fleet.*` events review fan-out
/// steps use. Lane tokens coalesce through a `FleetActivityBatch`.
pub struct HostFleetSink {
    sink: Arc<dyn EventSink>,
    session: String,
    source: harness_protocol::FleetSource,
    batch: FleetActivityBatch,
    /// Where a running fleet's stop signal is kept for `cancel_fleet`.
    cancels: FleetCancels,
}

impl HostFleetSink {
    pub fn new(
        sink: Arc<dyn EventSink>,
        session: String,
        source: harness_protocol::FleetSource,
        cancels: FleetCancels,
    ) -> Self {
        Self {
            batch: FleetActivityBatch::new(sink.clone(), session.clone()),
            sink,
            session,
            source,
            cancels,
        }
    }

    fn key(&self, fleet: &str) -> (String, String) {
        (self.session.clone(), fleet.to_string())
    }
}

impl harness_agent::fleet::FleetSink for HostFleetSink {
    fn started(
        &self,
        fleet: &str,
        labels: &[String],
        cancel: CancellationToken,
        call: Option<&str>,
    ) {
        self.cancels
            .lock()
            .expect("fleet cancels poisoned")
            .insert(self.key(fleet), cancel);
        self.sink.emit(ProtocolEvent::FleetStarted {
            session: self.session.clone(),
            fleet: fleet.to_string(),
            agents: labels.to_vec(),
            source: self.source,
            call: call.map(str::to_string),
        });
    }

    fn event(&self, fleet: &str, event: &harness_agent::fleet::FleetEvent) {
        self.batch.forward(fleet, event);
    }

    fn finished(&self, fleet: &str) {
        self.cancels
            .lock()
            .expect("fleet cancels poisoned")
            .remove(&self.key(fleet));
        self.batch.flush_fleet(fleet);
        self.sink.emit(ProtocolEvent::FleetCompleted {
            session: self.session.clone(),
            fleet: fleet.to_string(),
        });
    }
}

/// The default dev-server lifecycle sink: statuses go straight onto the
/// protocol stream. Hosts with native preview surfaces (the desktop's child
/// webview) wrap or replace it via [`crate::HostHooks`].
pub struct ProtocolPreviewSink {
    pub sink: Arc<dyn EventSink>,
    pub session: String,
}

impl PreviewSink for ProtocolPreviewSink {
    fn status(&self, status: &PreviewStatus) {
        self.sink
            .emit(translate::preview_status(&self.session, status));
    }
}

/// The default preview lens for hosts without a screenshot surface: the agent
/// is told to verify through logs/console instead.
pub struct NoScreenshotLens;

#[async_trait]
impl PreviewLens for NoScreenshotLens {
    async fn screenshot(&self) -> Result<Vec<u8>, String> {
        Err(
            "preview screenshots aren't supported on this host — verify with \
             dev_server_logs and preview_console instead"
                .to_string(),
        )
    }
    fn console_tail(&self, _n: usize) -> Vec<ConsoleLine> {
        Vec::new()
    }
}

// --- Inert stand-ins for listing-only registries ----------------------------

/// An inert question bridge — never invoked; only the tool's
/// name/description/schema are read.
pub struct NullAsker;

#[async_trait]
impl QuestionAsker for NullAsker {
    async fn ask(&self, _: &[Question]) -> Result<Option<Vec<QuestionAnswer>>, ToolError> {
        Ok(None)
    }
}

/// An inert canvas bridge — never invoked.
pub struct NullCanvasSink;

#[async_trait]
impl CanvasSink for NullCanvasSink {
    async fn show(&self, _: &CanvasDoc) -> Result<Option<String>, ToolError> {
        Ok(None)
    }
}

/// An inert viewer bridge — never invoked.
pub struct NullViewerSink;

#[async_trait]
impl harness_tools::ViewerSink for NullViewerSink {
    async fn open(&self, _: &harness_tools::FileView) -> Result<Option<String>, ToolError> {
        Ok(None)
    }
}

/// An inert fleet sink — never invoked.
pub struct NullFleetSink;

impl harness_agent::fleet::FleetSink for NullFleetSink {
    fn started(&self, _: &str, _: &[String], _: CancellationToken, _: Option<&str>) {}
    fn event(&self, _fleet: &str, _event: &harness_agent::fleet::FleetEvent) {}
    fn finished(&self, _fleet: &str) {}
}

/// An inert preview sink — never invoked.
pub struct NullPreviewSink;

impl PreviewSink for NullPreviewSink {
    fn status(&self, _status: &PreviewStatus) {}
}

/// An inert preview lens — never invoked.
pub struct NullPreviewLens;

#[async_trait]
impl PreviewLens for NullPreviewLens {
    async fn screenshot(&self) -> Result<Vec<u8>, String> {
        Err("not available".into())
    }
    fn console_tail(&self, _n: usize) -> Vec<ConsoleLine> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct RecordingSink(StdMutex<Vec<ProtocolEvent>>);

    impl EventSink for RecordingSink {
        fn emit(&self, event: ProtocolEvent) {
            self.0.lock().unwrap().push(event);
        }
    }

    fn lane_token(index: usize, text: &str) -> FleetEvent {
        FleetEvent::Agent {
            index,
            event: Arc::new(AgentEvent::Token(text.to_string())),
        }
    }

    #[test]
    fn fleet_batch_coalesces_tokens_per_lane_and_flushes_on_lane_events() {
        let sink = Arc::new(RecordingSink::default());
        let batch = FleetActivityBatch::new(sink.clone(), "s1".into());

        // Interleaved lanes buffer independently — no cross-lane flushing —
        // and so do two fleets' lanes of the same index.
        batch.forward("f1", &lane_token(0, "alpha "));
        batch.forward("f1", &lane_token(1, "beta "));
        batch.forward("f2", &lane_token(0, "other fleet "));
        batch.forward("f1", &lane_token(0, "one"));
        batch.forward("f1", &lane_token(1, "two"));
        assert!(sink.0.lock().unwrap().is_empty());

        // A lane's completion flushes that lane's tokens first, in order.
        batch.forward(
            "f1",
            &FleetEvent::TaskCompleted {
                index: 0,
                label: "a".into(),
                lane: "l0".into(),
                ok: true,
                stopped: None,
                tokens_used: 10,
                summary: "done".into(),
            },
        );
        {
            let events = sink.0.lock().unwrap();
            match &events[..] {
                [ProtocolEvent::FleetActivity {
                    fleet, agent, text, ..
                }, ProtocolEvent::FleetAgent {
                    agent: done,
                    fleet: done_fleet,
                    ..
                }] => {
                    assert_eq!(
                        (fleet.as_str(), *agent, text.as_str()),
                        ("f1", 0, "alpha one")
                    );
                    assert_eq!((done_fleet.as_str(), *done), ("f1", 0));
                }
                other => panic!("expected lane-0 flush then completion, got {other:?}"),
            }
        }

        // Settling one fleet ships only its buffers; the other fleet's lane
        // survives until its own flush.
        batch.flush_fleet("f1");
        match sink.0.lock().unwrap().last() {
            Some(ProtocolEvent::FleetActivity {
                fleet, agent, text, ..
            }) => {
                assert_eq!(
                    (fleet.as_str(), *agent, text.as_str()),
                    ("f1", 1, "beta two")
                );
            }
            other => panic!("expected lane-1 tail, got {other:?}"),
        }
        batch.flush_all();
        let events = sink.0.lock().unwrap();
        match events.last() {
            Some(ProtocolEvent::FleetActivity {
                fleet, agent, text, ..
            }) => {
                assert_eq!(
                    (fleet.as_str(), *agent, text.as_str()),
                    ("f2", 0, "other fleet ")
                );
            }
            other => panic!("expected the other fleet's lane, got {other:?}"),
        }
    }

    #[test]
    fn fleet_batch_flushes_an_aged_lane_so_slow_lanes_stay_live() {
        let sink = Arc::new(RecordingSink::default());
        let batch = FleetActivityBatch::new(sink.clone(), "s1".into());

        batch.forward("f", &lane_token(0, "slow "));
        std::thread::sleep(
            crate::service::STREAM_BATCH_MAX_AGE + std::time::Duration::from_millis(10),
        );
        // Under the byte threshold, but the run is old — the next token ships
        // it so a trickling lane's ticker keeps moving.
        batch.forward("f", &lane_token(0, "drip"));
        let events = sink.0.lock().unwrap();
        match &events[..] {
            [ProtocolEvent::FleetActivity { agent, text, .. }] => {
                assert_eq!((*agent, text.as_str()), (0, "slow drip"));
            }
            other => panic!("expected the aged lane to flush, got {other:?}"),
        }
    }
}
