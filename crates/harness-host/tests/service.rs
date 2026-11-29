//! The session service driven exactly the way a host transport (Tauri IPC,
//! HTTP server) drives it: build against a scripted mock LLM endpoint, run
//! turns, and assert on the protocol events a client would receive.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use harness_config::features::FeatureFlags;
use harness_host::{EventSink, SessionService};
use harness_llm::OxenClient;
use harness_protocol::{ProtocolEvent, QuestionAnswer, ToolPhase};
use harness_store::HistoryStore;

/// Collects every emitted protocol event for assertions.
#[derive(Default)]
struct CollectingSink(Mutex<Vec<ProtocolEvent>>);

impl EventSink for CollectingSink {
    fn emit(&self, event: ProtocolEvent) {
        self.0.lock().unwrap().push(event);
    }
}

impl CollectingSink {
    fn events(&self) -> Vec<ProtocolEvent> {
        self.0.lock().unwrap().clone()
    }
}

/// Isolate every test in this binary from the user's real `~/.oxen-harness`
/// (tool prefs, permissions, skills would otherwise leak into agent builds).
/// One shared config home for the whole binary: set once, kept alive forever.
fn isolate_config_home() {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    let path = HOME.get_or_init(|| {
        let dir = tempfile::tempdir().expect("config home");
        dir.keep()
    });
    std::env::set_var("OXEN_HARNESS_DIR", path);
}

const FINAL_SSE: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"The sum is 5.\"},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":200,\"completion_tokens\":10,\"total_tokens\":210}}\n\n",
    "data: [DONE]\n\n"
);

/// A scripted `ask_user_question` call, so one turn exercises tool events and
/// the question round-trip without any real tool side effects.
const ASK_SSE: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"ask_user_question\",\"arguments\":\"{\\\"questions\\\":[{\\\"question\\\":\\\"Which DB?\\\",\\\"header\\\":\\\"Storage\\\",\\\"options\\\":[{\\\"label\\\":\\\"SQLite\\\",\\\"description\\\":\\\"file\\\"},{\\\"label\\\":\\\"Postgres\\\",\\\"description\\\":\\\"server\\\"}],\\\"multiSelect\\\":false}]}\"}}]}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":5,\"total_tokens\":105}}\n\n",
    "data: [DONE]\n\n"
);

/// A service wired to `server_url`'s mock endpoint, an in-memory store, an
/// isolated workspace, and the collecting sink.
fn service_for(
    server_url: String,
    sink: Arc<CollectingSink>,
    workspace: &std::path::Path,
) -> Arc<SessionService> {
    service_with_features(server_url, sink, workspace, FeatureFlags::default())
}

fn service_with_features(
    server_url: String,
    sink: Arc<CollectingSink>,
    workspace: &std::path::Path,
    features: FeatureFlags,
) -> Arc<SessionService> {
    isolate_config_home();
    let url = server_url.clone();
    Arc::new(
        SessionService::builder(sink)
            .feature_flags(features)
            .cloud_model("claude-opus-4-8")
            .store(Arc::new(HistoryStore::open_in_memory().unwrap()))
            .active_project(workspace)
            .client_factory(move |model| Ok(OxenClient::new(url.clone(), "sk-test", model)))
            .build(),
    )
}

fn sse_mock(server: &mut mockito::ServerGuard, body: &'static str) -> mockito::Mock {
    server
        .mock("POST", "/chat/completions")
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(body)
        .expect(1)
        .create()
}

/// Poll `f` until it returns Some or the timeout lapses; dump the events the
/// sink actually saw on failure so a broken stream is diagnosable.
async fn wait_for<T>(sink: &CollectingSink, mut f: impl FnMut() -> Option<T>) -> T {
    for _ in 0..200 {
        if let Some(v) = f() {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!(
        "condition not met within timeout; events seen: {:#?}",
        sink.events()
    );
}

#[tokio::test]
async fn turn_streams_protocol_events_and_returns_text() {
    let mut server = mockito::Server::new_async().await;
    let m1 = sse_mock(&mut server, FINAL_SSE);

    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink.clone(), workspace.path());

    let info = service.new_session().await.expect("new session");
    assert!(!info.session_id.is_empty());
    assert_eq!(info.model, "claude-opus-4-8");

    let text = service
        .run_turn(&info.session_id, "say something".into(), vec![])
        .await
        .expect("turn runs");
    assert_eq!(text, "The sum is 5.");
    m1.assert_async().await;

    let events = sink.events();
    let session = info.session_id.as_str();

    // Turn lifecycle brackets the stream.
    assert!(matches!(
        events.first(),
        Some(ProtocolEvent::TurnStarted { session: s }) if s == session
    ));
    assert!(matches!(
        events.last(),
        Some(ProtocolEvent::TurnCompleted { session: s, text }) if s == session && text == "The sum is 5."
    ));

    // The streamed tokens concatenate to the final text, session-tagged.
    let streamed: String = events
        .iter()
        .filter_map(|e| match e {
            ProtocolEvent::Token { session: s, token } if s == session => Some(token.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(streamed, "The sum is 5.");

    // Usage reached the sink with the context window filled in.
    assert!(events.iter().any(|e| matches!(
        e,
        ProtocolEvent::Usage { session: s, tokens_used, .. } if s == session && *tokens_used > 0
    )));
}

#[tokio::test]
async fn question_round_trip_over_the_protocol() {
    let mut server = mockito::Server::new_async().await;
    let m1 = sse_mock(&mut server, ASK_SSE);
    let m2 = sse_mock(&mut server, FINAL_SSE);

    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink.clone(), workspace.path());

    let info = service.new_session().await.unwrap();
    let session = info.session_id.clone();

    // Drive the turn concurrently: it parks on the question until we answer.
    let turn = tokio::spawn({
        let service = service.clone();
        let session = session.clone();
        async move { service.run_turn(&session, "ask me".into(), vec![]).await }
    });

    // The question event arrives, session-tagged and carrying the payload.
    let (id, questions) = wait_for(&sink, || {
        sink.events().into_iter().find_map(|e| match e {
            ProtocolEvent::Question {
                session: s,
                id,
                questions,
            } if s == session => Some((id, questions)),
            _ => None,
        })
    })
    .await;
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].header, "Storage");
    assert_eq!(questions[0].options[0].label, "SQLite");

    // Answer it; the turn resumes and completes.
    service.answer_question(
        &id,
        vec![QuestionAnswer {
            header: "Storage".into(),
            question: "Which DB?".into(),
            selected: vec!["SQLite".into()],
        }],
    );
    let text = turn.await.unwrap().expect("turn completes");
    assert_eq!(text, "The sum is 5.");
    m1.assert_async().await;
    m2.assert_async().await;

    // The ask tool's start/end bracketed the question on the stream.
    let events = sink.events();
    assert!(events.iter().any(|e| matches!(
        e,
        ProtocolEvent::Tool { phase: ToolPhase::Start, name, .. } if name == "ask_user_question"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        ProtocolEvent::Tool { phase: ToolPhase::End, name, .. } if name == "ask_user_question"
    )));
}

#[tokio::test]
async fn session_lifecycle_new_resume_list_delete() {
    let mut server = mockito::Server::new_async().await;
    let _m1 = sse_mock(&mut server, FINAL_SSE);

    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink.clone(), workspace.path());

    let info = service.new_session().await.unwrap();
    service
        .run_turn(&info.session_id, "hello".into(), vec![])
        .await
        .unwrap();

    // The session lists (it has a user message now).
    let sessions = service.list_sessions().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, info.session_id);

    // Resume returns the transcript: user turn + assistant reply.
    let view = service.resume_session(&info.session_id).await.unwrap();
    assert!(!view.running);
    assert_eq!(view.info.session_id, info.session_id);
    let roles: Vec<&str> = view
        .messages
        .iter()
        .filter_map(|m| m["role"].as_str())
        .collect();
    assert!(roles.contains(&"user"));
    assert!(roles.contains(&"assistant"));

    // Raw persisted messages are readable without touching the live agent.
    let raw = service.session_messages(&info.session_id).unwrap();
    assert!(!raw.is_empty());

    // Delete removes it from history.
    service.delete_session(&info.session_id).await.unwrap();
    assert!(service.list_sessions().unwrap().is_empty());
}

#[tokio::test]
async fn set_model_swaps_the_live_agent() {
    let server = mockito::Server::new_async().await;
    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink.clone(), workspace.path());

    let info = service.new_session().await.unwrap();
    assert_eq!(info.model, "claude-opus-4-8");

    let info = service.set_model("some-other-model").await.unwrap();
    assert_eq!(info.model, "some-other-model");

    // The current session reports the swapped model too.
    let current = service.session_info().await.unwrap();
    assert_eq!(current.model, "some-other-model");
}

/// Switching tabs evicts the idle chat's agent, so coming back rebuilds it
/// from the store — on the model *that chat* was on, not whichever one the
/// other tab picked since.
#[tokio::test]
async fn each_chat_keeps_its_own_model_across_tab_switches() {
    let server = mockito::Server::new_async().await;
    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink.clone(), workspace.path());

    let first = service.new_session().await.unwrap();
    let second = service.new_session().await.unwrap();
    service
        .set_session_model(&second.session_id, "some-other-model")
        .await
        .unwrap();

    let view = service.resume_session(&first.session_id).await.unwrap();
    assert_eq!(view.info.model, "claude-opus-4-8");
    let view = service.resume_session(&second.session_id).await.unwrap();
    assert_eq!(view.info.model, "some-other-model");

    // The history list names each chat's own model too.
    let store = service.store().unwrap();
    assert_eq!(
        store.session_meta(&first.session_id).unwrap().model,
        "claude-opus-4-8"
    );
    assert_eq!(
        store.session_meta(&second.session_id).unwrap().model,
        "some-other-model"
    );

    // A tab's pick moves no other chat — but as the model last chosen, it is
    // what a chat opened afterwards starts on.
    let third = service.new_session().await.unwrap();
    assert_eq!(third.model, "some-other-model");
    let view = service.resume_session(&first.session_id).await.unwrap();
    assert_eq!(view.info.model, "claude-opus-4-8");
}

/// A turn holds its agent until the reply ends; a switch aimed at that chat
/// is refused at once rather than hanging the caller behind the reply.
#[tokio::test]
async fn a_chat_mid_turn_refuses_a_model_switch() {
    let mut server = mockito::Server::new_async().await;
    let _ask = sse_mock(&mut server, ASK_SSE);

    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink.clone(), workspace.path());
    let session = service.new_session().await.unwrap().session_id;

    // Park a turn on a question, so the chat is reliably mid-turn.
    let turn = tokio::spawn({
        let service = service.clone();
        let session = session.clone();
        async move { service.run_turn(&session, "ask me".into(), vec![]).await }
    });
    wait_for(&sink, || {
        sink.events()
            .iter()
            .any(|e| matches!(e, ProtocolEvent::Question { .. }))
            .then_some(())
    })
    .await;

    let err = service
        .set_session_model(&session, "some-other-model")
        .await
        .unwrap_err();
    assert!(err.contains("finish the current turn"), "{err}");
    let recorded = service.store().unwrap().session_meta(&session).unwrap();
    assert_eq!(recorded.model, "claude-opus-4-8");

    service.cancel_turn(&session).await;
    let _ = turn.await.unwrap();
}

/// Park a turn on its scripted question, so the chat is reliably mid-turn;
/// returns the running turn and the question's id.
async fn park_on_question(
    service: &Arc<SessionService>,
    sink: &Arc<CollectingSink>,
    session: &str,
) -> (tokio::task::JoinHandle<Result<String, String>>, String) {
    let turn = tokio::spawn({
        let service = service.clone();
        let session = session.to_string();
        async move { service.run_turn(&session, "ask me".into(), vec![]).await }
    });
    let id = wait_for(sink, || {
        sink.events().into_iter().find_map(|e| match e {
            ProtocolEvent::Question { id, .. } => Some(id),
            _ => None,
        })
    })
    .await;
    (turn, id)
}

fn position(events: &[ProtocolEvent], f: impl Fn(&ProtocolEvent) -> bool) -> usize {
    events
        .iter()
        .position(f)
        .unwrap_or_else(|| panic!("event not found in {events:#?}"))
}

/// A message queued while the turn works reaches the model at the turn's
/// next step — the request right after the tool round carries it — and the
/// client is told the moment it lands, inside the same turn.
#[tokio::test]
async fn a_queued_message_reaches_the_model_between_rounds_not_after_the_turn() {
    let mut server = mockito::Server::new_async().await;
    // The round after the question must carry the queued message.
    let next_round = server
        .mock("POST", "/chat/completions")
        .match_body(mockito::Matcher::Regex("also add an index".into()))
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(FINAL_SSE)
        .expect(1)
        .create();
    let _ask = sse_mock(&mut server, ASK_SSE);

    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink.clone(), workspace.path());
    let session = service.new_session().await.unwrap().session_id;
    let (turn, question) = park_on_question(&service, &sink, &session).await;

    assert!(service.interject(&session, "also add an index").await);
    service.answer_question(
        &question,
        vec![QuestionAnswer {
            header: "Storage".into(),
            question: "Which DB?".into(),
            selected: vec!["SQLite".into()],
        }],
    );
    assert_eq!(turn.await.unwrap().unwrap(), "The sum is 5.");
    next_round.assert_async().await;

    let events = sink.events();
    let delivered = position(&events, |e| {
        matches!(e, ProtocolEvent::Interjected { session: s, text }
            if *s == session && text == "also add an index")
    });
    let tool_done = position(&events, |e| {
        matches!(
            e,
            ProtocolEvent::Tool {
                phase: ToolPhase::End,
                ..
            }
        )
    });
    let completed = position(&events, |e| {
        matches!(e, ProtocolEvent::TurnCompleted { .. })
    });
    assert!(tool_done < delivered && delivered < completed);
    let turns = events
        .iter()
        .filter(|e| matches!(e, ProtocolEvent::TurnStarted { .. }))
        .count();
    assert_eq!(turns, 1, "delivered inside the running turn");
    // With no turn running there is nothing to steer.
    assert!(!service.interject(&session, "too late").await);
}

/// "Send now": stopping the turn runs what was queued for it at once, as its
/// own turn — and a message taken back before then never reaches the model.
#[tokio::test]
async fn stopping_a_turn_sends_what_was_queued_right_away() {
    let mut server = mockito::Server::new_async().await;
    let sent_now = server
        .mock("POST", "/chat/completions")
        .match_body(mockito::Matcher::Regex("go now".into()))
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(FINAL_SSE)
        .expect(1)
        .create();
    let _ask = sse_mock(&mut server, ASK_SSE);

    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink.clone(), workspace.path());
    let session = service.new_session().await.unwrap().session_id;
    let (turn, _question) = park_on_question(&service, &sink, &session).await;

    assert!(service.interject(&session, "an idea I dropped").await);
    assert_eq!(
        service.retract_interjections(&session).await,
        vec!["an idea I dropped"]
    );
    assert!(service.interject(&session, "go now").await);

    service.cancel_turn(&session).await;
    assert_eq!(turn.await.unwrap().unwrap(), "The sum is 5.");
    sent_now.assert_async().await;

    let events = sink.events();
    let delivered = position(
        &events,
        |e| matches!(e, ProtocolEvent::Interjected { text, .. } if text == "go now"),
    );
    let starts: Vec<usize> = events
        .iter()
        .enumerate()
        .filter(|(_, e)| matches!(e, ProtocolEvent::TurnStarted { .. }))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(starts.len(), 2, "the queued message ran as its own turn");
    assert!(starts[0] < delivered && delivered < starts[1]);
    let transcript = serde_json::to_string(&service.session_messages(&session).unwrap()).unwrap();
    assert!(transcript.contains("go now"));
    assert!(!transcript.contains("an idea I dropped"), "{transcript}");
}

/// The composer's permission picker: the switch belongs to one chat, takes
/// effect while its turn is parked (the gate is read per tool call), and is
/// never written to `permissions.json` — the desktop form of `--yolo`.
#[tokio::test]
async fn a_permission_mode_switch_is_live_per_chat_and_never_saved() {
    use harness_permissions::PermissionMode;

    let mut server = mockito::Server::new_async().await;
    let _ask = sse_mock(&mut server, ASK_SSE);
    let sink = Arc::new(CollectingSink::default());
    let ws = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink.clone(), ws.path());

    let first = service.session_info().await.unwrap();
    assert_eq!(first.permission_mode, "relaxed");
    let second = service.new_session().await.unwrap();

    let turn = tokio::spawn({
        let service = service.clone();
        let session = first.session_id.clone();
        async move { service.run_turn(&session, "ask me".into(), vec![]).await }
    });
    wait_for(&sink, || {
        sink.events()
            .iter()
            .any(|e| matches!(e, ProtocolEvent::Question { .. }))
            .then_some(())
    })
    .await;

    let mode = service
        .set_session_permission_mode(&first.session_id, PermissionMode::Bypass)
        .await
        .unwrap();
    assert_eq!(mode, PermissionMode::Bypass);
    // A client rejoining the running chat sees the mode it is running under.
    let view = service.resume_session(&first.session_id).await.unwrap();
    assert!(view.running);
    assert_eq!(view.info.permission_mode, "bypass");

    service.cancel_turn(&first.session_id).await;
    let _ = turn.await.unwrap();

    let other = service.resume_session(&second.session_id).await.unwrap();
    assert_eq!(other.info.permission_mode, "relaxed");
    assert_eq!(harness_permissions::policy::load_global().mode, None);
}

/// The switch names its chat, so it lands there even when another chat is
/// the one in view.
#[tokio::test]
async fn a_model_switch_targets_the_named_chat_not_the_one_in_view() {
    let server = mockito::Server::new_async().await;
    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink.clone(), workspace.path());

    let first = service.new_session().await.unwrap();
    let second = service.new_session().await.unwrap(); // now in view

    let info = service
        .set_session_model(&first.session_id, "some-other-model")
        .await
        .unwrap();
    assert_eq!(info.session_id, first.session_id);
    assert_eq!(info.model, "some-other-model");

    let in_view = service.session_info().await.unwrap();
    assert_eq!(in_view.session_id, second.session_id);
    assert_eq!(in_view.model, "claude-opus-4-8");
}

/// Two chats, two models, both turns in flight at once: each request goes
/// out under its own chat's model.
#[tokio::test]
async fn chats_run_in_parallel_on_different_models() {
    let mut server = mockito::Server::new_async().await;
    let turn_on = |server: &mut mockito::ServerGuard, model: &str| {
        server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::PartialJson(
                serde_json::json!({ "model": model }),
            ))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(FINAL_SSE)
            .expect(1)
            .create()
    };
    let opus = turn_on(&mut server, "claude-opus-4-8");
    let other = turn_on(&mut server, "some-other-model");

    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink.clone(), workspace.path());

    let first = service.new_session().await.unwrap();
    let second = service.new_session().await.unwrap();
    service
        .set_session_model(&second.session_id, "some-other-model")
        .await
        .unwrap();

    let (a, b) = tokio::join!(
        service.run_turn(&first.session_id, "go".into(), vec![]),
        service.run_turn(&second.session_id, "go".into(), vec![]),
    );
    a.expect("first chat's turn");
    b.expect("second chat's turn");
    opus.assert_async().await;
    other.assert_async().await;
}

/// A recorded model that the configured endpoint never served (a local
/// model whose server is gone, an imported transcript) can't be honored:
/// the chat reopens on the default instead of failing every turn.
#[tokio::test]
async fn a_chat_from_another_endpoint_reopens_on_the_default_model() {
    let server = mockito::Server::new_async().await;
    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink.clone(), workspace.path());

    let foreign = service
        .store()
        .unwrap()
        .create_session(&harness_store::SessionMeta {
            workspace: workspace.path().display().to_string(),
            model: "qwen-local".into(),
            provider: "oxen".into(),
            base_url: "http://127.0.0.1:1".into(),
            ..Default::default()
        })
        .unwrap();

    let view = service.resume_session(&foreign).await.unwrap();
    assert_eq!(view.info.model, "claude-opus-4-8");
}

/// Reopening on the default is silent (opening a chat changes nothing); the
/// first turn that actually runs on it says so in the chat and brings the
/// row along, so the history list and the picker name the same model.
#[tokio::test]
async fn a_fallback_is_announced_and_recorded_when_the_chat_next_runs() {
    let mut server = mockito::Server::new_async().await;
    let _reply = sse_mock(&mut server, FINAL_SSE);
    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink.clone(), workspace.path());

    let store = service.store().unwrap();
    let foreign = store
        .create_session(&harness_store::SessionMeta {
            workspace: workspace.path().display().to_string(),
            model: "model-from-elsewhere".into(),
            provider: "oxen".into(),
            base_url: "https://elsewhere.example/api/ai".into(),
            mode: harness_store::MODE_CLOUD.into(),
            ..Default::default()
        })
        .unwrap();

    service.resume_session(&foreign).await.unwrap();
    assert_eq!(
        store.session_meta(&foreign).unwrap().model,
        "model-from-elsewhere",
        "opening a chat must not rewrite it"
    );

    service
        .run_turn(&foreign, "go".into(), vec![])
        .await
        .expect("turn runs on the default");

    let notices: Vec<String> = sink
        .events()
        .into_iter()
        .filter_map(|e| match e {
            ProtocolEvent::Notice { session, text, .. } if session == foreign => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("model-from-elsewhere"), "{notices:?}");
    assert!(notices[0].contains("claude-opus-4-8"), "{notices:?}");

    let recorded = store.session_meta(&foreign).unwrap();
    assert_eq!(recorded.model, "claude-opus-4-8");
    assert_eq!(recorded.base_url, server.url());
}

/// A stand-in local server "serving" `model` — a sleeping process, so who may
/// replace or shut a server down can be tested without loading weights.
fn fake_local_server(model: &str) -> harness_local::LocalServer {
    let child = tokio::process::Command::new("sleep")
        .arg("60")
        .kill_on_drop(true)
        .spawn()
        .expect("spawn a stand-in server process");
    harness_local::LocalServer::fake(child, model)
}

async fn serving(service: &SessionService) -> Option<String> {
    let guard = service.local_server.lock().await;
    guard.as_ref().map(|s| s.model_id().to_string())
}

/// A session row for a chat on local model `model`.
fn local_chat(workspace: &std::path::Path, model: &str) -> harness_store::SessionMeta {
    harness_store::SessionMeta {
        workspace: workspace.display().to_string(),
        model: model.into(),
        provider: "oxen".into(),
        base_url: "http://127.0.0.1:1/v1".into(),
        mode: harness_store::MODE_LOCAL.into(),
        ..Default::default()
    }
}

/// New chats default to local model A while another chat is mid-reply on
/// local model B. Opening a chat loads nothing, so B's server must survive
/// it — here A isn't even installed, so the chat falls back to the cloud
/// model without touching B on the way.
#[tokio::test]
async fn a_new_chat_never_kills_a_local_server_another_chat_is_replying_on() {
    let server = mockito::Server::new_async().await;
    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink.clone(), workspace.path());
    let store = service.store().unwrap();

    // A chat mid-reply on B: its row names B, its turn holds its agent and
    // has a stop signal registered.
    let busy = service.new_session().await.unwrap().session_id;
    let on_b = local_chat(workspace.path(), "model-b");
    store
        .set_session_model(
            &busy,
            &harness_store::SessionEndpoint {
                model: &on_b.model,
                base_url: &on_b.base_url,
                mode: &on_b.mode,
                context_window: None,
            },
        )
        .unwrap();
    let agent = service.agent_for(&busy).await.unwrap();
    let _turn = agent.lock().await;
    service
        .cancels
        .lock()
        .await
        .insert(busy.clone(), tokio_util::sync::CancellationToken::new());
    *service.local_server.lock().await = Some(fake_local_server("model-b"));
    *service.local_model.lock().await = Some("model-a".into());

    let fresh = service.new_session().await.unwrap();

    assert_eq!(fresh.model, "claude-opus-4-8");
    assert_eq!(serving(&service).await.as_deref(), Some("model-b"));
}

/// The server is kept for the model new chats start on — that model, not
/// just "some local default". A different model nobody is on is dropped.
#[tokio::test]
async fn a_local_server_nothing_uses_is_shut_down_even_with_another_local_default() {
    let server = mockito::Server::new_async().await;
    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink.clone(), workspace.path());
    let chat = service.new_session().await.unwrap().session_id;
    *service.local_model.lock().await = Some("model-a".into());

    // Reopening the chat already in memory builds nothing; it only sweeps.
    *service.local_server.lock().await = Some(fake_local_server("model-b"));
    service.resume_session(&chat).await.unwrap();
    assert_eq!(serving(&service).await, None);

    *service.local_server.lock().await = Some(fake_local_server("model-a"));
    service.resume_session(&chat).await.unwrap();
    assert_eq!(serving(&service).await.as_deref(), Some("model-a"));
}

/// The same model id on a different endpoint is still a different place:
/// the chat says it moved, and its row follows it to the current connection.
#[tokio::test]
async fn an_endpoint_change_under_the_same_model_id_is_announced_and_recorded() {
    let mut server = mockito::Server::new_async().await;
    let _reply = sse_mock(&mut server, FINAL_SSE);
    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink.clone(), workspace.path());

    let store = service.store().unwrap();
    let moved = store
        .create_session(&harness_store::SessionMeta {
            workspace: workspace.path().display().to_string(),
            model: "claude-opus-4-8".into(),
            provider: "oxen".into(),
            base_url: "https://elsewhere.example/api/ai".into(),
            mode: harness_store::MODE_CLOUD.into(),
            ..Default::default()
        })
        .unwrap();

    service.resume_session(&moved).await.unwrap();
    service
        .run_turn(&moved, "go".into(), vec![])
        .await
        .expect("turn runs on the current connection");

    let notices = notices_for(&sink, &moved);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("elsewhere.example"), "{notices:?}");
    let recorded = store.session_meta(&moved).unwrap();
    assert_eq!(recorded.model, "claude-opus-4-8");
    assert_eq!(recorded.base_url, server.url());

    // Said once: the row now matches, so the next turn is quiet.
    let _again = sse_mock(&mut server, FINAL_SSE);
    service
        .run_turn(&moved, "more".into(), vec![])
        .await
        .unwrap();
    assert_eq!(notices_for(&sink, &moved).len(), 1);
}

/// A code review makes model calls on the chat's agent just as a turn does,
/// so it gets the same preparation — here, the fallback is settled first.
#[tokio::test]
async fn a_code_review_prepares_the_chat_like_a_turn_does() {
    let server = mockito::Server::new_async().await;
    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink.clone(), workspace.path());

    let store = service.store().unwrap();
    let foreign = store
        .create_session(&harness_store::SessionMeta {
            workspace: workspace.path().display().to_string(),
            model: "model-from-elsewhere".into(),
            provider: "oxen".into(),
            base_url: "https://elsewhere.example/api/ai".into(),
            mode: harness_store::MODE_CLOUD.into(),
            ..Default::default()
        })
        .unwrap();
    service.resume_session(&foreign).await.unwrap();

    // Nothing to review in an empty directory; the preparation is the point.
    let _ = service.run_code_review(&foreign, None).await;

    assert_eq!(notices_for(&sink, &foreign).len(), 1);
    assert_eq!(
        store.session_meta(&foreign).unwrap().model,
        "claude-opus-4-8"
    );
    assert!(
        !service.cancels.lock().await.contains_key(&foreign),
        "the review's stop signal must not outlive it"
    );
}

/// The notices a chat was sent, in order.
fn notices_for(sink: &CollectingSink, session: &str) -> Vec<String> {
    sink.events()
        .into_iter()
        .filter_map(|e| match e {
            ProtocolEvent::Notice {
                session: s, text, ..
            } if s == session => Some(text),
            _ => None,
        })
        .collect()
}

/// A chat started here records how it is reached, so a later resume can tell
/// a cloud chat from a local one without guessing from its address.
#[tokio::test]
async fn a_new_chat_records_its_mode() {
    let server = mockito::Server::new_async().await;
    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink.clone(), workspace.path());

    let info = service.new_session().await.unwrap();
    let store = service.store().unwrap();
    assert_eq!(
        store.session_meta(&info.session_id).unwrap().mode,
        harness_store::MODE_CLOUD
    );

    service
        .set_session_model(&info.session_id, "some-other-model")
        .await
        .unwrap();
    assert_eq!(
        store.session_meta(&info.session_id).unwrap().mode,
        harness_store::MODE_CLOUD
    );
}

#[tokio::test]
async fn cancel_turn_without_a_running_turn_is_a_noop() {
    let server = mockito::Server::new_async().await;
    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink, workspace.path());

    let info = service.new_session().await.unwrap();
    service.cancel_turn(&info.session_id).await; // must not panic or error
}

#[tokio::test]
async fn answering_an_unknown_question_id_is_ignored() {
    let server = mockito::Server::new_async().await;
    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink, workspace.path());

    service.answer_question("nope", vec![]); // silently ignored
    service.answer_approval(
        "nope",
        harness_protocol::ApprovalAnswer {
            decision: "once".into(),
            message: None,
        },
    );
}

/// The thread overview end-to-end: a turn leaves a titled, fresh entry;
/// finishing and reopening round-trip; the seen mark is recorded.
#[tokio::test]
async fn thread_snapshot_derives_entries_and_finish_round_trips() {
    let mut server = mockito::Server::new_async().await;
    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink, workspace.path());

    let mock = sse_mock(&mut server, FINAL_SSE);
    let info = service.new_session().await.unwrap();
    let session = info.session_id.clone();
    service
        .run_turn(&session, "what is 2 + 3?".to_string(), vec![])
        .await
        .unwrap();
    mock.assert_async().await;

    // A curation verdict surfaces on the entry.
    let store = service.store().unwrap();
    store.set_review_status(&session, "kept").unwrap();

    let snapshot = service.thread_snapshot().await.unwrap();
    assert!(snapshot.running.is_empty());
    let entry = snapshot
        .entries
        .iter()
        .find(|e| e.id == session)
        .expect("the session has an entry");
    assert_eq!(entry.title, "what is 2 + 3?");
    assert_eq!(entry.finished_at, 0);
    assert_eq!(entry.seen_at, 0, "never opened since the mark existed");
    assert_eq!(entry.review_status, "kept");
    // The reply landed: not mid-turn.
    assert!(!entry.mid_turn);

    // A thread with work in flight refuses to finish — a list's render gate
    // can race a turn start, so the contract lives server-side.
    service
        .cancels
        .lock()
        .await
        .insert(session.clone(), tokio_util::sync::CancellationToken::new());
    let err = service.finish_session(&session).await.unwrap_err();
    assert!(err.contains("mid-turn"), "got: {err}");
    service.cancels.lock().await.remove(&session);

    // Finish, see it in the snapshot, then reopen.
    let finished_at = service.finish_session(&session).await.unwrap();
    assert!(finished_at > 0);
    let snapshot = service.thread_snapshot().await.unwrap();
    let entry = snapshot.entries.iter().find(|e| e.id == session).unwrap();
    assert_eq!(entry.finished_at, finished_at);

    service.reopen_session(&session).unwrap();
    let snapshot = service.thread_snapshot().await.unwrap();
    let entry = snapshot.entries.iter().find(|e| e.id == session).unwrap();
    assert_eq!(entry.finished_at, 0);

    // Finishing a session that doesn't exist is a clean error.
    assert!(service.finish_session("nope").await.is_err());

    // Marking seen lands on the entry the next snapshot reports.
    let seen = service.mark_session_seen(&session).unwrap();
    assert!(seen > 0);
    let snapshot = service.thread_snapshot().await.unwrap();
    let entry = snapshot.entries.iter().find(|e| e.id == session).unwrap();
    assert_eq!(entry.seen_at, seen);
}

/// The other half of the finish/turn-start race: however the two interleave,
/// a running thread is never finished. `finish_session` holds the running-set
/// lock across its check-and-write (tested above); here, a run that starts
/// AFTER a finish landed clears the mark — running again means open again.
#[tokio::test]
async fn a_run_starting_on_a_finished_thread_reopens_it() {
    let mut server = mockito::Server::new_async().await;
    let _m = sse_mock(&mut server, FINAL_SSE);
    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink, workspace.path());

    let info = service.new_session().await.unwrap();
    service
        .run_turn(&info.session_id, "hello".into(), vec![])
        .await
        .unwrap();
    service.finish_session(&info.session_id).await.unwrap();

    service
        .run_turn(&info.session_id, "actually, keep going".into(), vec![])
        .await
        .unwrap();
    let snapshot = service.thread_snapshot().await.unwrap();
    let entry = snapshot
        .entries
        .iter()
        .find(|e| e.id == info.session_id)
        .unwrap();
    assert_eq!(
        entry.finished_at, 0,
        "a thread that ran again must not stay finished"
    );
}

/// Deleting a chat with a run in flight stops the run FIRST and waits for it
/// to deregister — history must never vanish under an agent still executing
/// tools. The fake run mirrors the real turn's contract: it removes itself
/// from the running set only after its post-cancel cleanup.
#[tokio::test]
async fn deleting_a_running_chat_cancels_and_awaits_the_run() {
    let mut server = mockito::Server::new_async().await;
    let _m = sse_mock(&mut server, FINAL_SSE);
    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink, workspace.path());

    let info = service.new_session().await.unwrap();
    service
        .run_turn(&info.session_id, "hello".into(), vec![])
        .await
        .unwrap();

    let token = tokio_util::sync::CancellationToken::new();
    service
        .cancels
        .lock()
        .await
        .insert(info.session_id.clone(), token.clone());
    let fake_turn = {
        let service = service.clone();
        let id = info.session_id.clone();
        let token = token.clone();
        tokio::spawn(async move {
            token.cancelled().await;
            // "final persistence" before deregistering, like a real turn.
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            service.cancels.lock().await.remove(&id);
        })
    };

    service.delete_session(&info.session_id).await.unwrap();
    assert!(token.is_cancelled(), "delete must stop the run");
    assert!(service.list_sessions().unwrap().is_empty());
    fake_turn.await.unwrap();
}

#[tokio::test]
async fn agent_patch_requires_ownership_and_exact_review_and_applies_in_subdirectory() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "user.email", "test@example.test"]);
    std::fs::create_dir(root.join("app")).unwrap();
    std::fs::write(root.join("app/file"), "before\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "initial"]);
    let service = service_for(
        "http://127.0.0.1:1".into(),
        Arc::default(),
        &root.join("app"),
    );
    let store = service.store().unwrap();
    let session = store
        .create_session(&harness_store::SessionMeta {
            workspace: root.join("app").display().to_string(),
            ..Default::default()
        })
        .unwrap();
    let lane = store
        .create_session(&harness_store::SessionMeta {
            parent_session: session.clone(),
            ..Default::default()
        })
        .unwrap();
    let stranger = store
        .create_session(&harness_store::SessionMeta::default())
        .unwrap();
    let worktrees = harness_agent::worktree::create(&root.join("app"), "host", 1).unwrap();
    std::fs::write(worktrees[0].path().join("file"), "after\n").unwrap();
    let snapshot =
        harness_agent::worktree::WorktreeSnapshot::capture(&worktrees[0], &lane).unwrap();
    store
        .save_session_state(&lane, harness_agent::LANE_WORKSPACE_STATE, &snapshot)
        .unwrap();
    drop(worktrees);
    assert!(service.agent_patch(&stranger, &lane).is_err());
    assert!(service
        .apply_agent_patch(&session, &lane, "old patch")
        .await
        .unwrap_err()
        .contains("Review"));
    service
        .apply_agent_patch(&session, &lane, &snapshot.patch)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("app/file")).unwrap(),
        "after\n"
    );
    assert!(service
        .apply_agent_patch(&session, &lane, &snapshot.patch)
        .await
        .unwrap_err()
        .contains("not applied"));
    assert_eq!(
        std::fs::read_to_string(root.join("app/file")).unwrap(),
        "after\n"
    );
}

#[tokio::test]
async fn workflow_uses_oxen_rewrite_records_outputs_and_rejects_stale_runs() {
    use serde_json::json;
    let workspace = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new_async().await;
    let mock=server.mock("POST","/chat/completions").with_header("content-type","application/json").with_body(json!({"choices":[{"message":{"role":"assistant","content":"A luminous cabin above the clouds."}}],"usage":{"prompt_tokens":10,"completion_tokens":8}}).to_string()).expect(1).create_async().await;
    let service = service_for(
        server.url(),
        Arc::new(CollectingSink::default()),
        workspace.path(),
    );
    let session = service.new_session().await.unwrap().session_id;
    let graph = json!({"version":1,"title":"Rewrite","nodes":[{"id":"p","kind":"prompt","position":{"x":0,"y":0},"config":{"text":"cabin in clouds"}},{"id":"r","kind":"rewrite","position":{"x":1,"y":0}},{"id":"o","kind":"output","position":{"x":2,"y":0}}],"edges":[{"id":"a","source":"p","target":"r","target_port":"prompt"},{"id":"b","source":"r","target":"o","target_port":"input"}]});
    let doc = service
        .save_document(&session, "test.graph.json", &graph.to_string(), None)
        .await
        .unwrap();
    let engine = service.workbench(&session).await.unwrap();
    assert!(engine
        .start(&doc.path, Some("stale"))
        .await
        .unwrap_err()
        .contains("changed on disk"));
    let run = engine.start(&doc.path, Some(&doc.revision)).await.unwrap();
    let done = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let run = engine.status(&run.id).unwrap();
            if run.status != "queued" && run.status != "running" {
                break run;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(done.status, "succeeded", "{:?}", done.error);
    assert_eq!(
        done.nodes["o"].outputs[0].value,
        "A luminous cabin above the clouds."
    );
    assert_eq!(
        service
            .store()
            .unwrap()
            .usage_for_session(&session)
            .unwrap()
            .completion_tokens,
        8
    );
    mock.assert_async().await;
    assert!(service
        .read_document("unknown-session", "test.graph.json")
        .unwrap_err()
        .contains("unknown work context"));
    engine.gate.set_plan_mode(true);
    assert!(engine
        .start(&doc.path, None)
        .await
        .unwrap_err()
        .contains("plan"));
}

#[tokio::test]
async fn bundled_view_descriptors_are_discoverable_and_openable_without_backend_registration() {
    use serde_json::json;
    let workspace = tempfile::tempdir().unwrap();
    let sink = Arc::new(CollectingSink::default());
    let service = service_for("http://127.0.0.1:1".into(), sink, workspace.path());
    let session = service.new_session().await.unwrap().session_id;
    service
        .save_document(&session, "notes/a.notes.json", "{}", None)
        .await
        .unwrap();
    service
        .workbench_request(
            &session,
            "register_views",
            json!({"views":[{
                "id":"community.notes","title":"Notes","description":"Project notes",
                "file_patterns":["*.notes.json"],"requires_file":true,"priority":20,
                "document_schema":{"type":"object","properties":{"text":{"type":"string"}}}
            }]}),
        )
        .await
        .unwrap();
    let available = service
        .workbench_request(&session, "list", json!({}))
        .await
        .unwrap();
    let notes = available["views"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == "community.notes")
        .unwrap();
    assert_eq!(
        notes["document_schema"]["properties"]["text"]["type"],
        "string"
    );
    let opened = service
        .workbench_request(&session, "open", json!({"path":"notes/a.notes.json"}))
        .await
        .unwrap();
    assert_eq!(opened["view"], "community.notes");
    assert!(service.workbench_request(&session,"register_views",json!({"views":[{
        "id":"package:spoofed","title":"Spoof","description":"","file_patterns":[],"requires_file":false
    }]})).await.unwrap_err().contains("invalid bundled view id"));
}

#[tokio::test]
async fn release_flags_disable_authoring_but_keep_file_views_and_workflows() {
    use serde_json::json;
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(
        "http://127.0.0.1:1".into(),
        Arc::new(CollectingSink::default()),
        workspace.path(),
    );
    let session = service.new_session().await.unwrap().session_id;
    let agent = service.agent_or_build(&session).await.unwrap();
    let tools = agent.lock().await.tool_definitions();
    assert!(!tools
        .iter()
        .any(|tool| tool["function"]["name"] == "develop_view"));
    assert!(tools
        .iter()
        .any(|tool| tool["function"]["name"] == "open_view"));
    for action in ["scaffold", "preview", "check", "status", "install"] {
        let error = service
            .workbench_request(
                &session,
                "develop",
                json!({
                    "action": action, "source": "views/demo", "id": "demo.view", "title": "Demo"
                }),
            )
            .await
            .unwrap_err();
        assert!(error.contains("customization is disabled"), "{error}");
    }
    assert!(!workspace.path().join("views").exists());
    assert!(service
        .workbench(&session)
        .await
        .unwrap()
        .preview_lease()
        .await
        .is_err());
    for view in ["view-studio", "view-manager"] {
        assert!(service.workbench_request(&session, "register_views", json!({"views":[{
            "id": view, "title": "Authoring", "description": "", "file_patterns": [], "requires_file": false
        }]})).await.unwrap_err().contains("customization is disabled"));
        assert!(service
            .workbench_request(&session, "open", json!({"view":view}))
            .await
            .is_err());
    }
    for (path, expected) in [
        ("notes.txt", "editor"),
        ("studio.graph.json", "workflow"),
        ("report.canvas.json", "canvas"),
    ] {
        service
            .save_document(&session, path, "{}", None)
            .await
            .unwrap();
        assert_eq!(service.read_document(&session, path).unwrap().content, "{}");
        let opened = service
            .workbench_request(&session, "open", json!({"path":path}))
            .await
            .unwrap();
        assert_eq!(opened["view"], expected);
    }
}

#[tokio::test]
async fn view_authoring_is_workspace_scoped_and_keeps_drafts_per_conversation() {
    use serde_json::json;
    let workspace = tempfile::tempdir().unwrap();
    let sink = Arc::new(CollectingSink::default());
    let service = service_with_features(
        "http://127.0.0.1:1".into(),
        sink,
        workspace.path(),
        FeatureFlags {
            workbench_customization: true,
            ..FeatureFlags::default()
        },
    );
    let first = service.new_session().await.unwrap().session_id;
    let second = service.new_session().await.unwrap().session_id;
    let agent = service.agent_or_build(&first).await.unwrap();
    assert!(agent
        .lock()
        .await
        .tool_definitions()
        .iter()
        .any(|tool| tool["function"]["name"] == "develop_view"));
    let result = service
        .workbench_request(
            &first,
            "develop",
            json!({"action":"scaffold","source":"views/demo","id":"demo.view","title":"Demo"}),
        )
        .await
        .unwrap();
    assert!(result["candidate"]["digest"].is_string());
    assert!(workspace.path().join("views/demo/oxen-view.d.ts").is_file());
    service
        .workbench_request(
            &first,
            "develop",
            json!({
                "action":"install", "source":"views/demo", "digest":result["candidate"]["digest"]
            }),
        )
        .await
        .unwrap();
    let listed = service
        .workbench_request(&first, "list", json!({}))
        .await
        .unwrap();
    assert!(listed["views"]
        .as_array()
        .unwrap()
        .iter()
        .any(|view| view["id"] == "package:demo.view"));

    let release = service_for(
        "http://127.0.0.1:1".into(),
        Arc::new(CollectingSink::default()),
        workspace.path(),
    );
    let release_session = release.new_session().await.unwrap().session_id;
    let listed = release
        .workbench_request(&release_session, "list", json!({}))
        .await
        .unwrap();
    assert!(!listed["views"]
        .as_array()
        .unwrap()
        .iter()
        .any(|view| view["id"] == "package:demo.view"));
    assert!(release
        .workbench_request(
            &release_session,
            "open",
            json!({"view":"package:demo.view"})
        )
        .await
        .is_err());
    assert!(harness_runtime::view_packages::installed()
        .unwrap()
        .iter()
        .any(|package| package.manifest.id == "demo.view"));
    assert!(service
        .workbench_request(
            &first,
            "develop",
            json!({"action":"check","source":"../outside"})
        )
        .await
        .unwrap_err()
        .contains("invalid"));
    let a = service.workbench(&first).await.unwrap();
    let b = service.workbench(&second).await.unwrap();
    a.view_state("demo.view", Some(json!({"draft":"keep this"})))
        .await
        .unwrap();
    assert_eq!(
        a.view_state("demo.view", None).await.unwrap()["draft"],
        "keep this"
    );
    assert!(a.view_state("another.view", None).await.unwrap().is_null());
    assert!(b.view_state("demo.view", None).await.unwrap().is_null());
    a.gate.set_plan_mode(true);
    assert!(service
        .workbench_request(
            &first,
            "develop",
            json!({"action":"scaffold","source":"views/blocked","id":"blocked","title":"Blocked"})
        )
        .await
        .unwrap_err()
        .contains("plan"));
    assert!(!workspace.path().join("views/blocked").exists());
}

/// A scripted `run_shell` call that starts a background task.
const BACKGROUND_SHELL_SSE: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_bg\",\"type\":\"function\",\"function\":{\"name\":\"run_shell\",\"arguments\":\"{\\\"command\\\":\\\"until [ -e release ]; do sleep 0.01; done; echo render-finished\\\",\\\"is_background\\\":true}\"}}]}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":5,\"total_tokens\":105}}\n\n",
    "data: [DONE]\n\n"
);

const QUEUED_SSE: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Started — I'll show it the moment it lands.\"},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":200,\"completion_tokens\":10,\"total_tokens\":210}}\n\n",
    "data: [DONE]\n\n"
);

#[tokio::test]
async fn background_work_that_finishes_while_idle_is_announced_and_delivered() {
    let mut server = mockito::Server::new_async().await;
    let started = sse_mock(&mut server, BACKGROUND_SHELL_SSE);
    let queued = sse_mock(&mut server, QUEUED_SSE);

    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink.clone(), workspace.path());
    let session = service.new_session().await.expect("new session").session_id;

    // Nothing pending yet: no turn runs.
    assert_eq!(service.deliver_pending(&session).await, Ok(None));

    let text = service
        .run_turn(&session, "render it in the background".into(), vec![])
        .await
        .expect("turn runs");
    assert!(text.contains("the moment it lands"), "{text}");
    started.assert_async().await;
    queued.assert_async().await;

    // The task outlives the turn, so nothing delivered it yet; its end is
    // announced so the idle client can act on it.
    assert!(!sink
        .events()
        .iter()
        .any(|e| { matches!(e, ProtocolEvent::Notice { kind, .. } if kind == "background_task") }));
    // The task waits on this gate, so it finishes only now — after the turn.
    std::fs::write(workspace.path().join("release"), "").unwrap();
    wait_for(&sink, || {
        sink.events()
            .iter()
            .any(|e| matches!(e, ProtocolEvent::DeliveryReady { session: s } if *s == session))
            .then_some(())
    })
    .await;

    let delivered = sse_mock(&mut server, FINAL_SSE);
    let reply = service
        .deliver_pending(&session)
        .await
        .expect("delivery turn");
    assert_eq!(reply.as_deref(), Some("The sum is 5."));
    delivered.assert_async().await;

    let transcript = service.session_messages(&session).unwrap();
    assert!(
        transcript
            .iter()
            .any(|m| m.to_string().contains("render-finished")),
        "the task's output reaches the model"
    );
    // Delivered once: a second call has nothing to do.
    assert_eq!(service.deliver_pending(&session).await, Ok(None));
}

/// The local-model lifecycle against a real `llama-server` — the one path a
/// mock endpoint can't stand in for. Needs the runtime and a downloaded
/// model, so it only runs when asked:
///
/// ```bash
/// OXEN_HARNESS_LIVE_LOCAL=<installed model id> \
///   cargo nextest run -p harness-host --run-ignored only live_local
/// ```
///
/// It uses whatever `OXEN_HARNESS_DIR` points at (default `~/.oxen-harness`)
/// for the runtime and weights; chats go to an in-memory store.
#[tokio::test]
#[ignore = "needs llama-server and a downloaded model; set OXEN_HARNESS_LIVE_LOCAL"]
async fn live_local_chat_loads_its_model_on_send_not_on_open() {
    let model = std::env::var("OXEN_HARNESS_LIVE_LOCAL")
        .expect("set OXEN_HARNESS_LIVE_LOCAL to an installed local model id");
    // The real runtime and weights, under a scratch config home: remembering
    // the last model writes `models.json`, and a test mustn't move the
    // user's own default.
    let real = std::env::var_os("OXEN_HARNESS_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| dirs_home().join(".oxen-harness"));
    let scratch = tempfile::tempdir().unwrap();
    for shared in ["models", "runtime"] {
        std::os::unix::fs::symlink(real.join(shared), scratch.path().join(shared)).unwrap();
    }
    std::env::set_var("OXEN_HARNESS_DIR", scratch.path());
    let cloud = mockito::Server::new_async().await;
    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let url = cloud.url();
    let service = Arc::new(
        SessionService::builder(sink.clone())
            .cloud_model("claude-opus-4-8")
            .store(Arc::new(HistoryStore::open_in_memory().unwrap()))
            .active_project(workspace.path())
            .client_factory(move |model| Ok(OxenClient::new(url.clone(), "sk-test", model)))
            .build(),
    );
    let serving = || async {
        let guard = service.local_server.lock().await;
        guard.as_ref().map(|s| s.model_id().to_string())
    };
    let say_hi = |session: String| {
        let service = service.clone();
        async move {
            let prompt = "Reply with the single word: hi. Do not call any tools.";
            let turn = service.run_turn(&session, prompt.into(), vec![]);
            match tokio::time::timeout(Duration::from_secs(300), turn).await {
                Ok(result) => result.expect("local turn runs"),
                Err(_) => {
                    service.cancel_turn(&session).await;
                    panic!("local turn timed out");
                }
            }
        }
    };

    // Picking a local model swaps it into the chat in place — and loads
    // nothing until the chat is sent to.
    let chat = service.new_session().await.unwrap().session_id;
    let info = service
        .set_session_local_model(&chat, &model)
        .await
        .expect("local model picked");
    assert_eq!(info.session_id, chat);
    assert_eq!(info.model, model);
    assert_eq!(serving().await, None);
    let store = service.store().unwrap();
    assert_eq!(
        store.session_meta(&chat).unwrap().mode,
        harness_store::MODE_LOCAL
    );
    say_hi(chat.clone()).await;
    assert_eq!(serving().await.as_deref(), Some(model.as_str()));

    // It is the model last used, so a new chat starts on it, riding the
    // server that is already up.
    let other = service.new_session().await.unwrap();
    assert_eq!(other.model, model);
    assert_eq!(serving().await.as_deref(), Some(model.as_str()));

    // Moving that chat (and so the default) to cloud lets the server go:
    // the local chat is out of memory, and nothing else needs it.
    service
        .set_session_model(&other.session_id, "claude-opus-4-8")
        .await
        .unwrap();
    assert_eq!(serving().await, None);

    // Reopening the local chat names its model but loads nothing…
    let view = service.resume_session(&chat).await.unwrap();
    assert_eq!(view.info.model, model);
    assert_eq!(serving().await, None);

    // …sending to it does.
    say_hi(chat.clone()).await;
    assert_eq!(serving().await.as_deref(), Some(model.as_str()));

    // Going cloud in that chat lets the server go.
    service
        .set_session_model(&chat, "claude-opus-4-8")
        .await
        .unwrap();
    assert_eq!(serving().await, None);
}

fn dirs_home() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("HOME").expect("HOME is set"))
}

/// The composer's speed picker: a chat may run its model on a service tier
/// the catalog lists for it, the tier rides every call to that model, it
/// survives the chat being evicted and rebuilt, and a model switch drops it.
#[tokio::test]
async fn a_service_tier_is_per_chat_validated_restored_and_cleared_by_a_model_switch() {
    let mut server = mockito::Server::new_async().await;
    let fast = server
        .mock("POST", "/chat/completions")
        .match_body(mockito::Matcher::Regex(
            r#""model":"gpt-6-1-sol".*"service_tier":"ultrafast""#.into(),
        ))
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(FINAL_SSE)
        .expect(1)
        .create_async()
        .await;
    let sink = Arc::new(CollectingSink::default());
    let ws = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink.clone(), ws.path());
    // What a catalog fetch caches for a model with an ultrafast tier.
    harness_local::limits::record([(
        "gpt-6-1-sol".to_string(),
        harness_local::limits::ModelLimits {
            service_tiers: vec!["ultrafast".into()],
            ..Default::default()
        },
    )]);

    let chat = service.session_info().await.unwrap().session_id;
    let err = service
        .set_session_service_tier(&chat, Some("ultrafast"))
        .await
        .unwrap_err();
    assert!(err.contains("doesn't offer"), "{err}");

    let info = service
        .set_session_model(&chat, "gpt-6-1-sol")
        .await
        .unwrap();
    assert_eq!(info.service_tiers, vec!["ultrafast".to_string()]);
    assert_eq!(info.service_tier, None);
    let err = service
        .set_session_service_tier(&chat, Some("warp"))
        .await
        .unwrap_err();
    assert!(err.contains("doesn't offer the warp"), "{err}");
    let info = service
        .set_session_service_tier(&chat, Some("ultrafast"))
        .await
        .unwrap();
    assert_eq!(info.service_tier.as_deref(), Some("ultrafast"));

    service.run_turn(&chat, "hi".into(), vec![]).await.unwrap();
    fast.assert_async().await;

    // Another chat takes the foreground; the idle one is evicted and later
    // rebuilt from the store — on the tier it chose.
    let other = service.new_session().await.unwrap();
    assert_eq!(other.service_tier, None);
    assert!(service.agent_for(&chat).await.is_none(), "evicted");
    let rebuilt = service.agent_or_build(&chat).await.unwrap();
    let info = service.info_for(&*rebuilt.lock().await);
    assert_eq!(info.service_tier.as_deref(), Some("ultrafast"));

    // A model switch starts the next model on its default tier, and coming
    // back doesn't resurrect the old choice.
    let info = service
        .set_session_model(&chat, "claude-opus-4-8")
        .await
        .unwrap();
    assert_eq!((info.service_tier, info.service_tiers.len()), (None, 0));
    let info = service
        .set_session_model(&chat, "gpt-6-1-sol")
        .await
        .unwrap();
    assert_eq!(info.service_tier, None);

    // Back to the default explicitly is always allowed.
    let info = service.set_session_service_tier(&chat, None).await.unwrap();
    assert_eq!(info.service_tier, None);
}

#[tokio::test]
async fn cancelling_a_generation_no_process_is_running_settles_it() {
    let server = mockito::Server::new_async().await;
    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink, workspace.path());

    // A row a process that has since exited left mid-job: in the manifest,
    // running nowhere.
    let orphan: harness_media::MediaItem = serde_json::from_value(serde_json::json!({
        "id": "local-ghost",
        "session": "s1",
        "kind": "image",
        "model": "m",
        "prompt": "an ox",
        "status": "queued",
        "created_at": harness_media::library::now_unix(),
    }))
    .unwrap();
    harness_media::MediaLibrary::new(workspace.path(), "generations")
        .record(orphan)
        .unwrap();
    let status = |service: &SessionService| {
        service
            .list_media(workspace.path())
            .into_iter()
            .find(|i| i.id == "local-ghost")
            .map(|i| i.status)
    };
    assert_eq!(status(&service).as_deref(), Some("queued"));

    service.cancel_media("local-ghost").await.unwrap();
    assert_eq!(status(&service).as_deref(), Some("cancelled"));
}

#[tokio::test]
async fn only_a_generation_that_produced_nothing_can_be_deleted() {
    let server = mockito::Server::new_async().await;
    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink, workspace.path());
    let library = harness_media::MediaLibrary::new(workspace.path(), "generations");
    for (id, status) in [
        ("bad", "failed"),
        ("busy", "processing"),
        ("done", "succeeded"),
    ] {
        let row: harness_media::MediaItem = serde_json::from_value(serde_json::json!({
            "id": id,
            "session": "s1",
            "kind": "image",
            "model": "m",
            "prompt": "an ox",
            "status": status,
            "path": (status == "succeeded").then_some("generations/ox.png"),
            "created_at": harness_media::library::now_unix(),
        }))
        .unwrap();
        library.record(row).unwrap();
    }
    let ids = |service: &SessionService| {
        let mut ids: Vec<String> = service
            .list_media(workspace.path())
            .into_iter()
            .map(|i| i.id)
            .collect();
        ids.sort();
        ids
    };

    service.delete_media(workspace.path(), "bad").unwrap();
    assert_eq!(ids(&service), ["busy", "done"]);

    let busy = service.delete_media(workspace.path(), "busy").unwrap_err();
    assert!(busy.contains("cancel it first"), "{busy}");
    let done = service.delete_media(workspace.path(), "done").unwrap_err();
    assert!(done.contains("has an output"), "{done}");
    assert!(service.delete_media(workspace.path(), "nope").is_err());
    assert_eq!(ids(&service), ["busy", "done"]);
}

/// A valid 1×1 PNG, the smallest real image an attachment can carry.
const PNG_1X1: [u8; 70] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x64, 0x60, 0xf8, 0x5f,
    0x0f, 0x00, 0x02, 0x87, 0x01, 0x80, 0xeb, 0x47, 0xba, 0x92, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

#[tokio::test]
async fn image_chips_survive_reopening_the_chat_in_a_fresh_service() {
    isolate_config_home();
    let mut server = mockito::Server::new_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let store = Arc::new(HistoryStore::open_in_memory().unwrap());
    let url = server.url();
    let service_on = |store: Arc<HistoryStore>| {
        let url = url.clone();
        Arc::new(
            SessionService::builder(Arc::new(CollectingSink::default()))
                .cloud_model("claude-opus-4-8")
                .store(store)
                .active_project(workspace.path())
                .client_factory(move |model| Ok(OxenClient::new(url.clone(), "sk-test", model)))
                .build(),
        )
    };

    let first = service_on(store.clone());
    let session = first.new_session().await.unwrap().session_id;
    let dropped = workspace.path().join("hero.png");
    std::fs::write(&dropped, PNG_1X1).unwrap();
    let m1 = sse_mock(&mut server, FINAL_SSE);
    first
        .run_turn(
            &session,
            "draw this".into(),
            vec![dropped.to_string_lossy().into_owned()],
        )
        .await
        .unwrap();
    m1.assert_async().await;
    let stored = std::fs::read_dir(workspace.path().join(".oxen-harness/attachments"))
        .unwrap()
        .next()
        .expect("the turn stored its image")
        .unwrap()
        .path();

    // The app restarts: a fresh service over the same history. The next turn
    // drops a new image, then the stored copy again. Staging a known path
    // hands back its existing label, so the stored copy keeps `[Image #1]`
    // and the new one numbers after it only if the registry came back from
    // the history; an empty one would hand the new image `#1`.
    drop(first);
    let fresh = workspace.path().join("style.png");
    std::fs::write(&fresh, PNG_1X1).unwrap();
    let reopened = service_on(store);
    let m2 = server
        .mock("POST", "/chat/completions")
        .match_body(mockito::Matcher::Regex(
            r"Attached: \[Image #2\] style\.png, \[Image #1\] [0-9a-f]+\.png".into(),
        ))
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(FINAL_SSE)
        .expect(1)
        .create_async()
        .await;
    reopened
        .run_turn(
            &session,
            "again".into(),
            vec![
                fresh.to_string_lossy().into_owned(),
                stored.to_string_lossy().into_owned(),
            ],
        )
        .await
        .unwrap();
    m2.assert_async().await;
}

/// A scripted `write_file` call that creates `fresh.txt`.
const WRITE_SSE: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_w\",\"type\":\"function\",\"function\":{\"name\":\"write_file\",\"arguments\":\"{\\\"path\\\":\\\"fresh.txt\\\",\\\"contents\\\":\\\"made by the turn\\\"}\"}}]}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
    "data: [DONE]\n\n"
);

#[tokio::test]
async fn a_rewind_forks_the_chat_restores_its_files_and_can_be_undone() {
    let mut server = mockito::Server::new_async().await;
    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("kept.txt"), "here all along").unwrap();
    let service = service_for(server.url(), sink.clone(), workspace.path());
    let info = service.new_session().await.unwrap();
    let session = info.session_id.clone();

    let _first = sse_mock(&mut server, FINAL_SSE);
    service
        .run_turn(&session, "just talk".into(), vec![])
        .await
        .unwrap();
    server.reset();
    let _write = sse_mock(&mut server, WRITE_SSE);
    let _done = server
        .mock("POST", "/chat/completions")
        .match_body(mockito::Matcher::Regex("wrote".into()))
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(FINAL_SSE)
        .create();
    service
        .run_turn(&session, "make a file".into(), vec![])
        .await
        .unwrap();
    let fresh = workspace.path().join("fresh.txt");
    assert!(fresh.exists(), "events: {:#?}", sink.events());

    let points = service.rewind_points(&session).unwrap();
    assert_eq!(
        points
            .iter()
            .map(|p| p.preview.as_str())
            .collect::<Vec<_>>(),
        ["just talk", "make a file"]
    );
    let to = points[1].turn_seq;
    let plan = service.rewind_plan(&session, to).await.unwrap();
    let expected = vec![harness_protocol::RewindFileChange {
        path: "fresh.txt".into(),
        action: harness_protocol::RewindFileAction::Remove,
    }];
    assert_eq!(plan.changes, expected);

    let outcome = service.rewind_session(&session, to, true).await.unwrap();
    assert_eq!(outcome.restored, expected);
    assert!(!fresh.exists());
    assert!(workspace.path().join("kept.txt").exists());
    // The fork holds the first exchange only; the original keeps everything.
    let fork = outcome.view.info.session_id.clone();
    assert_ne!(fork, session);
    assert_eq!(service.rewind_points(&fork).unwrap().len(), 1);
    assert_eq!(service.rewind_points(&session).unwrap().len(), 2);

    let token = outcome
        .undo_token
        .expect("a restore hands back an undo token");
    let undone = service.undo_rewind_files(&fork, &token).await.unwrap();
    assert_eq!(undone.len(), 1);
    assert!(fresh.exists());
}

#[tokio::test]
async fn a_rewind_that_leaves_files_alone_reports_none_restored() {
    let mut server = mockito::Server::new_async().await;
    let sink = Arc::new(CollectingSink::default());
    let workspace = tempfile::tempdir().unwrap();
    let service = service_for(server.url(), sink, workspace.path());
    let session = service.new_session().await.unwrap().session_id;
    let _reply = sse_mock(&mut server, FINAL_SSE);
    service
        .run_turn(&session, "just talk".into(), vec![])
        .await
        .unwrap();

    let to = service.rewind_points(&session).unwrap()[0].turn_seq;
    assert!(service
        .rewind_plan(&session, to)
        .await
        .unwrap()
        .changes
        .is_empty());
    let outcome = service.rewind_session(&session, to, true).await.unwrap();
    assert!(outcome.restored.is_empty());
    assert_eq!(outcome.undo_token, None);
    assert!(outcome.view.messages.iter().all(|m| m["role"] != "user"));
}
