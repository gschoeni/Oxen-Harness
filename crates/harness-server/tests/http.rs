//! The HTTP protocol end to end: a real server on an ephemeral port, a real
//! (mock-LLM-backed) session service behind it, and a plain HTTP client — the
//! exact way a third-party UI consumes the harness.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use harness_llm::OxenClient;
use harness_server::{serve_on_ephemeral_port, ServerHandle};
use harness_store::HistoryStore;
use serde_json::{json, Value};

const TOKEN: &str = "test-token-123";

fn isolate_config_home() {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    let path = HOME.get_or_init(|| tempfile::tempdir().expect("config home").keep());
    std::env::set_var("OXEN_HARNESS_DIR", path);
    // No hub credentials leak in from the developer's machine: the media
    // routes must see "no key", not a real (or stale) login.
    std::env::set_var("OXEN_CONFIG_DIR", path);
    std::env::remove_var("OXEN_API_KEY");
}

const FINAL_SSE: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"The sum is 5.\"},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":200,\"completion_tokens\":10,\"total_tokens\":210}}\n\n",
    "data: [DONE]\n\n"
);

const ASK_SSE: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"ask_user_question\",\"arguments\":\"{\\\"questions\\\":[{\\\"question\\\":\\\"Which DB?\\\",\\\"header\\\":\\\"Storage\\\",\\\"options\\\":[{\\\"label\\\":\\\"SQLite\\\",\\\"description\\\":\\\"file\\\"},{\\\"label\\\":\\\"Postgres\\\",\\\"description\\\":\\\"server\\\"}],\\\"multiSelect\\\":false}]}\"}}]}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":5,\"total_tokens\":105}}\n\n",
    "data: [DONE]\n\n"
);

/// Boot a server wired to `llm_url`'s mock endpoint, returning its handle.
async fn boot(llm_url: String, workspace: &std::path::Path) -> ServerHandle {
    isolate_config_home();
    let url = llm_url.clone();
    let workspace = workspace.to_path_buf();
    serve_on_ephemeral_port(harness_server::ServerConfig {
        token: TOKEN.to_string(),
        configure: Some(Box::new(move |builder| {
            builder
                .cloud_model("claude-opus-4-8")
                .active_project(workspace)
                .store(Arc::new(HistoryStore::open_in_memory().unwrap()))
                .client_factory(move |model| Ok(OxenClient::new(url.clone(), "sk-test", model)))
        })),
    })
    .await
    .expect("server boots")
}

fn client() -> reqwest::Client {
    reqwest::Client::new()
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

/// Read SSE `data:` payloads from a live response stream until `pred` matches
/// (returning the matching event) or the timeout lapses.
async fn next_matching(response: &mut reqwest::Response, pred: impl Fn(&Value) -> bool) -> Value {
    let mut buffer = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let chunk = tokio::time::timeout_at(deadline, response.chunk())
            .await
            .expect("timed out waiting for SSE event")
            .expect("stream read")
            .expect("stream ended before the expected event");
        buffer.push_str(&String::from_utf8_lossy(&chunk));
        while let Some(pos) = buffer.find("\n\n") {
            let frame: String = buffer.drain(..pos + 2).collect();
            for line in frame.lines() {
                if let Some(data) = line.strip_prefix("data: ") {
                    if let Ok(value) = serde_json::from_str::<Value>(data) {
                        if pred(&value) {
                            return value;
                        }
                    }
                }
            }
        }
    }
}

#[tokio::test]
async fn rejects_requests_without_the_bearer_token() {
    let llm = mockito::Server::new_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let server = boot(llm.url(), workspace.path()).await;

    // No token → 401.
    let response = client()
        .get(format!("{}/v1/sessions", server.base_url()))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 401);

    // Wrong token → 401.
    let response = client()
        .get(format!("{}/v1/sessions", server.base_url()))
        .bearer_auth("wrong")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 401);

    // Right token → 200.
    let response = client()
        .get(format!("{}/v1/sessions", server.base_url()))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);

    // The SSE endpoint also accepts the token as a query parameter (browser
    // EventSource can't set headers).
    let response = client()
        .get(format!("{}/v1/events?token={TOKEN}", server.base_url()))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
}

#[tokio::test]
async fn runs_a_turn_and_streams_protocol_events_over_sse() {
    let mut llm = mockito::Server::new_async().await;
    let m1 = sse_mock(&mut llm, FINAL_SSE);
    let workspace = tempfile::tempdir().unwrap();
    let server = boot(llm.url(), workspace.path()).await;
    let base = server.base_url();

    // Create a session.
    let info: Value = client()
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session = info["session_id"].as_str().unwrap().to_string();
    assert_eq!(info["model"], "claude-opus-4-8");

    // Open the event stream BEFORE the turn so we see it from the start.
    let mut events = client()
        .get(format!("{base}/v1/events?token={TOKEN}"))
        .send()
        .await
        .unwrap();

    // Run the turn.
    let turn: Value = client()
        .post(format!("{base}/v1/sessions/{session}/turns"))
        .bearer_auth(TOKEN)
        .json(&json!({"prompt": "say something"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(turn["text"], "The sum is 5.");
    m1.assert_async().await;

    // The stream carried the turn lifecycle and the streamed text.
    let started = next_matching(&mut events, |e| e["type"] == "turn.started").await;
    assert_eq!(started["session"], session.as_str());
    let token_event = next_matching(&mut events, |e| e["type"] == "agent.token").await;
    assert_eq!(token_event["token"], "The sum is 5.");
    let completed = next_matching(&mut events, |e| e["type"] == "turn.completed").await;
    assert_eq!(completed["text"], "The sum is 5.");
}

#[tokio::test]
async fn question_round_trip_over_http() {
    let mut llm = mockito::Server::new_async().await;
    let _m1 = sse_mock(&mut llm, ASK_SSE);
    let _m2 = sse_mock(&mut llm, FINAL_SSE);
    let workspace = tempfile::tempdir().unwrap();
    let server = boot(llm.url(), workspace.path()).await;
    let base = server.base_url();

    let info: Value = client()
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session = info["session_id"].as_str().unwrap().to_string();

    let mut events = client()
        .get(format!("{base}/v1/events?token={TOKEN}"))
        .send()
        .await
        .unwrap();

    // Fire the turn without waiting for it (it parks on the question).
    let turn_base = base.clone();
    let turn_session = session.clone();
    let turn = tokio::spawn(async move {
        client()
            .post(format!("{turn_base}/v1/sessions/{turn_session}/turns"))
            .bearer_auth(TOKEN)
            .json(&json!({"prompt": "ask me"}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });

    // The question arrives on the stream; answer it over REST.
    let question = next_matching(&mut events, |e| e["type"] == "agent.question").await;
    assert_eq!(question["session"], session.as_str());
    assert_eq!(question["questions"][0]["header"], "Storage");
    let id = question["id"].as_str().unwrap();

    let answered = client()
        .post(format!("{base}/v1/questions/{id}/answer"))
        .bearer_auth(TOKEN)
        .json(&json!({"answers": [{
            "header": "Storage",
            "question": "Which DB?",
            "selected": ["SQLite"],
        }]}))
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), 200);

    let turn = turn.await.unwrap();
    assert_eq!(turn["text"], "The sum is 5.");
}

#[tokio::test]
async fn session_lifecycle_and_replay() {
    let mut llm = mockito::Server::new_async().await;
    let _m1 = sse_mock(&mut llm, FINAL_SSE);
    let workspace = tempfile::tempdir().unwrap();
    let server = boot(llm.url(), workspace.path()).await;
    let base = server.base_url();

    let info: Value = client()
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session = info["session_id"].as_str().unwrap().to_string();

    client()
        .post(format!("{base}/v1/sessions/{session}/turns"))
        .bearer_auth(TOKEN)
        .json(&json!({"prompt": "hello"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // The session lists.
    let sessions: Value = client()
        .get(format!("{base}/v1/sessions"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sessions.as_array().unwrap().len(), 1);

    // Resuming returns the transcript.
    let view: Value = client()
        .get(format!("{base}/v1/sessions/{session}"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(view["running"], false);
    assert!(!view["messages"].as_array().unwrap().is_empty());

    // Raw messages endpoint works too.
    let raw: Value = client()
        .get(format!("{base}/v1/sessions/{session}/messages"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!raw.as_array().unwrap().is_empty());

    // A late subscriber with Last-Event-ID 0 replays the backlog: the turn's
    // events are still there.
    let mut events = client()
        .get(format!("{base}/v1/events?token={TOKEN}"))
        .header("Last-Event-ID", "0")
        .send()
        .await
        .unwrap();
    let replayed = next_matching(&mut events, |e| e["type"] == "turn.completed").await;
    assert_eq!(replayed["session"], session.as_str());

    // Cancel on an idle session is a 200 no-op.
    let response = client()
        .post(format!("{base}/v1/sessions/{session}/cancel"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);

    // Stopping a fleet that isn't running (or never was) is a 404, not a
    // silent no-op: a client's stop button learns the fleet already ended.
    let response = client()
        .post(format!(
            "{base}/v1/sessions/{session}/fleets/fleet-9/cancel"
        ))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 404);

    // Same for a single lane; and a session with no lanes lists none.
    let response = client()
        .post(format!("{base}/v1/sessions/{session}/agents/lane-9/cancel"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 404);
    let agents: Vec<Value> = client()
        .get(format!("{base}/v1/sessions/{session}/agents"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(agents.is_empty());

    // Background tasks: none yet, and killing an unknown one is a 404.
    let tasks: Vec<Value> = client()
        .get(format!("{base}/v1/sessions/{session}/tasks"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(tasks.is_empty());
    let response = client()
        .post(format!("{base}/v1/sessions/{session}/tasks/99/kill"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 404);

    // Media: the project's library is empty, the preferences round-trip,
    // and a cancel without a hub key is a plain 400 with a message.
    let media: Vec<Value> = client()
        .get(format!("{base}/v1/media"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(media.is_empty());
    let mut prefs: Value = client()
        .get(format!("{base}/v1/media/prefs"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prefs["output_dir"], "generations");
    assert_eq!(prefs["per_run_usd"], 1.0);
    prefs["per_run_usd"] = Value::Null;
    prefs["default_image_model"] = json!("nano-banana-2");
    let response = client()
        .put(format!("{base}/v1/media/prefs"))
        .bearer_auth(TOKEN)
        .json(&prefs)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 204);
    let prefs: Value = client()
        .get(format!("{base}/v1/media/prefs"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prefs["per_run_usd"], Value::Null);
    assert_eq!(prefs["default_image_model"], "nano-banana-2");
    let response = client()
        .post(format!("{base}/v1/media/nope/cancel"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    let body: Value = response.json().await.unwrap();
    assert!(
        body["error"]
            .as_str()
            .unwrap_or("")
            .starts_with("Media generation needs your Oxen API key."),
        "{body}"
    );

    // Delete removes it.
    let response = client()
        .delete(format!("{base}/v1/sessions/{session}"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let sessions: Value = client()
        .get(format!("{base}/v1/sessions"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(sessions.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn uploads_an_attachment_and_reports_health() {
    let llm = mockito::Server::new_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let server = boot(llm.url(), workspace.path()).await;
    let base = server.base_url();

    let health: Value = client()
        .get(format!("{base}/v1/health"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["status"], "ok");

    let uploaded: Value = client()
        .post(format!("{base}/v1/attachments?filename=note.txt"))
        .bearer_auth(TOKEN)
        .body("hello attachment")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let path = uploaded["path"].as_str().unwrap();
    assert!(path.ends_with("note.txt"));
    assert_eq!(std::fs::read_to_string(path).unwrap(), "hello attachment");
}

#[tokio::test]
async fn filters_events_by_session() {
    let mut llm = mockito::Server::new_async().await;
    let _m1 = sse_mock(&mut llm, FINAL_SSE);
    let _m2 = sse_mock(&mut llm, FINAL_SSE);
    let workspace = tempfile::tempdir().unwrap();
    let server = boot(llm.url(), workspace.path()).await;
    let base = server.base_url();

    let a: Value = client()
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let b: Value = client()
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session_a = a["session_id"].as_str().unwrap().to_string();
    let session_b = b["session_id"].as_str().unwrap().to_string();

    // Subscribe to session B only (and to A, to know when its turn is
    // over), then run a turn in session A.
    let subscribe = |session: String| {
        client()
            .get(format!("{base}/v1/events?token={TOKEN}&session={session}"))
            .send()
    };
    let mut events_a = subscribe(session_a.clone()).await.unwrap();
    let mut events_b = subscribe(session_b.clone()).await.unwrap();
    let run_turn = |session: String| {
        client()
            .post(format!("{base}/v1/sessions/{session}/turns"))
            .bearer_auth(TOKEN)
            .json(&json!({"prompt": "hello"}))
            .send()
    };

    run_turn(session_a.clone())
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    next_matching(&mut events_a, |e| e["type"] == "turn.completed").await;

    // Every A event is now behind us on the ordered bus. A turn in B then
    // marks the point in B's stream by which any leak would have shown up —
    // no sleeping to prove a negative.
    run_turn(session_b.clone())
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let completed = next_matching(&mut events_b, |e| {
        assert_ne!(
            e["session"],
            session_a.as_str(),
            "session A's events leaked into B's filtered stream: {e}"
        );
        e["type"] == "turn.completed"
    })
    .await;
    assert_eq!(completed["session"], session_b.as_str());
}

/// The study model's reply: one multiple-choice question about `src/lib.rs`.
const STUDY_SSE: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"[{\\\"kind\\\":\\\"multiple_choice\\\",\\\"prompt\\\":\\\"What does add return?\\\",\\\"options\\\":[\\\"a+b\\\",\\\"a-b\\\",\\\"a*b\\\",\\\"zero\\\"],\\\"answer\\\":0,\\\"explanation\\\":\\\"It adds.\\\",\\\"source_path\\\":\\\"src/lib.rs\\\",\\\"source_lines\\\":[1,1],\\\"difficulty\\\":1}]\"},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":300,\"completion_tokens\":40,\"total_tokens\":340}}\n\n",
    "data: [DONE]\n\n"
);

#[tokio::test]
async fn study_round_trip_over_http() {
    let mut llm = mockito::Server::new_async().await;
    let _m = sse_mock(&mut llm, STUDY_SSE);
    let workspace = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(workspace.path().join("src")).unwrap();
    std::fs::write(
        workspace.path().join("src/lib.rs"),
        "pub fn add(a: u32, b: u32) -> u32 { a + b }\n",
    )
    .unwrap();
    let server = boot(llm.url(), workspace.path()).await;
    let base = server.base_url();
    let info: Value = client()
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session = info["session_id"].as_str().unwrap().to_string();

    // A fresh project: one territory, nothing understood yet.
    let profile: Value = client()
        .get(format!("{base}/v1/sessions/{session}/study/profile"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(profile["level"], 1);
    assert_eq!(profile["territories"][0]["id"], "src");

    let batch: Value = client()
        .post(format!("{base}/v1/sessions/{session}/study/batch"))
        .bearer_auth(TOKEN)
        .json(&json!({"mode": "expedition", "count": 1}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let question = &batch["questions"][0];
    assert_eq!(question["prompt"], "What does add return?");
    assert_eq!(
        question["source_excerpt"],
        "pub fn add(a: u32, b: u32) -> u32 { a + b }"
    );
    // The answer never crosses the wire with the question.
    assert!(question.get("answer").is_none());
    // Two calls: the writer, then the checker (whose reply here isn't a
    // verdict, so nothing is dropped).
    assert_eq!(batch["tokens_used"], 680);

    let result: Value = client()
        .post(format!("{base}/v1/sessions/{session}/study/answer"))
        .bearer_auth(TOKEN)
        // Options are shuffled server-side; answering by text is accepted too.
        .json(&json!({"question_id": question["id"], "answer": "a+b"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(result["grade"]["verdict"], "full");
    assert_eq!(result["profile"]["answered"], 1);
    assert!(result["profile"]["understanding"].as_f64().unwrap() > 0.0);

    // Flagging the question strikes that answer from the record.
    let flagged: Value = client()
        .post(format!("{base}/v1/sessions/{session}/study/flag"))
        .bearer_auth(TOKEN)
        .json(&json!({"question_id": question["id"]}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(flagged["answered"], 0);

    // A mode with nothing to ask about says why, as a 400.
    let ride = client()
        .post(format!("{base}/v1/sessions/{session}/study/batch"))
        .bearer_auth(TOKEN)
        .json(&json!({"mode": "ride_along"}))
        .send()
        .await
        .unwrap();
    assert_eq!(ride.status(), 400);
    let body: Value = ride.json().await.unwrap();
    assert!(body["error"]
        .as_str()
        .unwrap()
        .contains("hasn't read or edited"));
}

/// The study game exists to be played while the agent works. A turn parked
/// mid-flight holds its session's agent for as long as it runs; the study
/// routes must answer anyway, model call included.
#[tokio::test]
async fn the_study_game_answers_while_a_turn_is_running() {
    let mut llm = mockito::Server::new_async().await;
    // Created first so study requests (told apart by their system prompts)
    // never take a reply meant for the turn.
    let study = llm
        .mock("POST", "/chat/completions")
        .match_body(mockito::Matcher::Regex(
            "You write short quiz questions|You check quiz questions".into(),
        ))
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(STUDY_SSE)
        .expect(2)
        .create();
    let _ask = sse_mock(&mut llm, ASK_SSE);
    let _final = sse_mock(&mut llm, FINAL_SSE);
    let workspace = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(workspace.path().join("src")).unwrap();
    std::fs::write(
        workspace.path().join("src/lib.rs"),
        "pub fn add(a: u32, b: u32) -> u32 { a + b }\n",
    )
    .unwrap();
    let server = boot(llm.url(), workspace.path()).await;
    let base = server.base_url();
    let info: Value = client()
        .post(format!("{base}/v1/sessions"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session = info["session_id"].as_str().unwrap().to_string();
    let mut events = client()
        .get(format!("{base}/v1/events?token={TOKEN}"))
        .send()
        .await
        .unwrap();

    // Start a turn and leave it running: it parks on a question.
    let (turn_base, turn_session) = (base.clone(), session.clone());
    let turn = tokio::spawn(async move {
        client()
            .post(format!("{turn_base}/v1/sessions/{turn_session}/turns"))
            .bearer_auth(TOKEN)
            .json(&json!({"prompt": "ask me"}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });
    let question = next_matching(&mut events, |e| e["type"] == "agent.question").await;
    assert!(!turn.is_finished(), "the turn is still in flight");

    // Every study route answers with the turn still running — within a
    // bound, so a route that waited on the agent would fail, not hang.
    let mid_turn = async {
        let get = |path: String| {
            let url = format!("{base}/v1/sessions/{session}/study/{path}");
            async move { client().get(url).bearer_auth(TOKEN).send().await.unwrap() }
        };
        let post = |path: &str, body: Value| {
            let url = format!("{base}/v1/sessions/{session}/study/{path}");
            async move {
                client()
                    .post(url)
                    .bearer_auth(TOKEN)
                    .json(&body)
                    .send()
                    .await
                    .unwrap()
            }
        };
        assert_eq!(get("profile".into()).await.status(), 200);
        let batch: Value = post("batch", json!({"mode": "expedition", "count": 1}))
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let id = batch["questions"][0]["id"].clone();
        let graded: Value = post("answer", json!({"question_id": id, "answer": "a+b"}))
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(graded["grade"]["verdict"], "full");
        assert_eq!(post("flag", json!({"question_id": id})).await.status(), 200);
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), mid_turn)
        .await
        .expect("study routes must not wait on the running turn");
    assert!(!turn.is_finished(), "and the turn was never disturbed");
    study.assert();

    // The turn then finishes normally.
    let id = question["id"].as_str().unwrap();
    client()
        .post(format!("{base}/v1/questions/{id}/answer"))
        .bearer_auth(TOKEN)
        .json(&json!({"answers": [{
            "header": "Storage",
            "question": "Which DB?",
            "selected": ["SQLite"],
        }]}))
        .send()
        .await
        .unwrap();
    assert_eq!(turn.await.unwrap()["text"], "The sum is 5.");
}

/// `POST /v1/model` switches the chat it names, not whichever one the server
/// has in view; without `session` it falls back to the chat in view.
#[tokio::test]
async fn a_model_switch_names_its_chat_over_http() {
    let llm = mockito::Server::new_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let server = boot(llm.url(), workspace.path()).await;
    let base = server.base_url();

    let base = &base;
    let new_session = || async move {
        let info: Value = client()
            .post(format!("{base}/v1/sessions"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        info["session_id"].as_str().unwrap().to_string()
    };
    let switch = |body: Value| async move {
        let info: Value = client()
            .post(format!("{base}/v1/model"))
            .bearer_auth(TOKEN)
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        info
    };
    let first = new_session().await;
    let second = new_session().await; // now in view

    let info = switch(json!({"model": "some-other-model", "session": first})).await;
    assert_eq!(info["session_id"], first.as_str());
    assert_eq!(info["model"], "some-other-model");

    let info = switch(json!({"model": "a-third-model"})).await;
    assert_eq!(info["session_id"], second.as_str());
    assert_eq!(info["model"], "a-third-model");

    // Each chat reopens on its own model.
    for (session, model) in [(&first, "some-other-model"), (&second, "a-third-model")] {
        let view: Value = client()
            .get(format!("{base}/v1/sessions/{session}"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(view["info"]["model"], model);
    }
}

/// The memory meter and the local image models page read these; a
/// local-media action about an unknown model is a 400 with a reason.
#[tokio::test]
async fn memory_and_local_media_status_answer() {
    let llm = mockito::Server::new_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let server = boot(llm.url(), workspace.path()).await;
    let base = server.base_url();

    let memory: Value = client()
        .get(format!("{base}/v1/memory"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(memory["processes"].is_array(), "{memory}");
    if cfg!(target_os = "macos") {
        assert!(
            memory["system"]["total_bytes"].as_u64().unwrap_or(0) > 0,
            "{memory}"
        );
    }

    let local: Value = client()
        .get(format!("{base}/v1/local-media"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = local["models"]
        .as_array()
        .map(|m| m.iter().filter_map(|x| x["id"].as_str()).collect())
        .unwrap_or_default();
    assert!(ids.contains(&"local/iris-3b-turbo"), "{local}");

    let response = client()
        .post(format!("{base}/v1/local-media/pull"))
        .bearer_auth(TOKEN)
        .json(&serde_json::json!({"id": "local/no-such-model"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    assert!(response
        .text()
        .await
        .unwrap()
        .contains("no local image model"));
}

#[tokio::test]
async fn lineups_stages_plan_mode_and_usage_over_http() {
    let mut llm = mockito::Server::new_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let server = boot(llm.url(), workspace.path()).await;
    let base = server.base_url();
    let post = |path: String, body: Value| async move {
        client()
            .post(path)
            .bearer_auth(TOKEN)
            .json(&body)
            .send()
            .await
            .unwrap()
    };
    let info: Value = post(format!("{base}/v1/sessions"), json!({}))
        .await
        .json()
        .await
        .unwrap();
    let session = info["session_id"].as_str().unwrap().to_string();
    let at = |tail: &str| format!("{base}/v1/sessions/{session}/{tail}");

    // Save a lineup for the project, list it, delete it.
    let saved: Value = client()
        .put(at("lineups"))
        .bearer_auth(TOKEN)
        .json(&json!({
            "scope": "project",
            "lineup": {"name": "team", "stages": [{"stage": "plan", "model": "planner"}]},
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved[0]["name"], "team");
    assert_eq!(saved[0]["scope"], "project");
    assert!(workspace
        .path()
        .join(".oxen-harness/lineups.json")
        .is_file());
    let invalid = client()
        .put(at("lineups"))
        .bearer_auth(TOKEN)
        .json(&json!({"lineup": {"name": " ", "stages": []}}))
        .send()
        .await
        .unwrap();
    assert!(!invalid.status().is_success());
    assert!(invalid.text().await.unwrap().contains("needs a name"));
    let left: Value = client()
        .delete(at("lineups/team?scope=project"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(left.as_array().unwrap().len(), 0);

    // Put the chat on an unsaved lineup: it moves to the implementing model.
    let lineup = json!({
        "name": "http-inline",
        "stages": [
            {"stage": "plan", "model": "planner", "effort": "high"},
            {"stage": "implement", "model": "coder"},
        ],
    });
    let info: Value = post(at("lineup"), json!({"lineup": lineup}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(info["model"], "coder");
    assert_eq!(info["lineup"]["stage"], "implement");
    assert_eq!(info["lineup"]["seats"][0]["effort"], "high");

    // Plan mode moves it to the planner; the turn is ledgered on that stage.
    let info: Value = post(at("plan-mode"), json!({"on": true}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        (&info["model"], &info["plan_mode"]),
        (&json!("planner"), &json!(true))
    );
    let planned = llm
        .mock("POST", "/chat/completions")
        .match_body(mockito::Matcher::AllOf(vec![
            mockito::Matcher::Regex(r#""model":"planner""#.into()),
            mockito::Matcher::Regex(r#""reasoning_effort":"high""#.into()),
        ]))
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(FINAL_SSE)
        .expect(1)
        .create();
    post(at("turns"), json!({"prompt": "plan it"}))
        .await
        .error_for_status()
        .unwrap();
    planned.assert();

    // No plan was written, so approving says so and nothing moves.
    let refused = post(at("plan/approve"), json!({})).await;
    assert!(!refused.status().is_success());
    assert!(refused.text().await.unwrap().contains("no plan found"));
    std::fs::create_dir_all(workspace.path().join(".oxen-harness/plans")).unwrap();
    std::fs::write(
        workspace.path().join(".oxen-harness/plans/p.md"),
        "## Approach\nDo it.",
    )
    .unwrap();
    let approved: Value = post(at("plan/approve"), json!({}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(approved["path"], ".oxen-harness/plans/p.md");
    assert!(approved["prompt"].as_str().unwrap().contains("Do it."));

    // A chat can be moved by hand to a stage it can sit in. Review runs
    // when a review is asked for, and an unknown stage is refused by name.
    let info: Value = post(at("stage"), json!({"stage": "fix"}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(info["lineup"]["stage"], "fix");
    let review = post(at("stage"), json!({"stage": "review"})).await;
    assert!(!review.status().is_success());
    assert!(review.text().await.unwrap().contains("/code-review"));
    let bad = post(at("stage"), json!({"stage": "deploy"})).await;
    assert!(bad.text().await.unwrap().contains("isn't a stage"));
    // Moving to plan by hand is plan mode: the tree locks.
    let info: Value = post(at("stage"), json!({"stage": "plan"}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        (&info["plan_mode"], &info["model"]),
        (&json!(true), &json!("planner"))
    );
    let info: Value = post(at("stage"), json!({"stage": "implement"}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        (&info["plan_mode"], &info["model"]),
        (&json!(false), &json!("coder"))
    );

    // A lineups file that can't be parsed is named, not shown as empty.
    std::fs::write(
        workspace.path().join(".oxen-harness/lineups.json"),
        "{ not json",
    )
    .unwrap();
    let broken = client()
        .get(at("lineups"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert!(!broken.status().is_success());
    assert!(broken
        .text()
        .await
        .unwrap()
        .contains("isn't a valid lineups file"));
    std::fs::remove_file(workspace.path().join(".oxen-harness/lineups.json")).unwrap();

    // The chat's spend by stage: one planning call, and the rows sum to the
    // total.
    let usage: Value = client()
        .get(at("usage"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(usage["by"], "stage");
    assert_eq!(usage["rows"][0]["key"], "plan");
    assert_eq!(usage["rows"][0]["models"], json!(["planner"]));
    assert_eq!(usage["total"]["calls"], 1);
    assert_eq!(
        usage["total"]["prompt_tokens"],
        usage["rows"][0]["prompt_tokens"]
    );
    let by_model: Value = client()
        .get(format!("{base}/v1/usage?by=model"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(by_model["rows"][0]["key"], "planner");
    let bad = client()
        .get(at("usage?by=colour"))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert!(bad.text().await.unwrap().contains("can't group by"));

    // Turning the lineup off returns the chat to the model it started on.
    let info: Value = post(at("lineup"), json!({})).await.json().await.unwrap();
    assert_eq!(info["model"], "claude-opus-4-8");
    assert!(info.get("lineup").is_none());
}
