//! Integration test for the agent (Ralph) loop.
//!
//! Uses a scripted mock Oxen endpoint: the first model response streams a tool
//! call, the second streams a final answer. A custom `add` tool runs in between.
//! This exercises the full loop end to end, including streaming, tool dispatch,
//! and verbatim history persistence.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use harness_agent::{Agent, AgentConfig, AgentEvent};
use harness_llm::OxenClient;
use harness_store::HistoryStore;
use harness_tools::{CallContext, Tool, ToolError, ToolRegistry};

struct AddTool;

#[async_trait]
impl Tool for AddTool {
    fn name(&self) -> &str {
        "add"
    }
    fn description(&self) -> &str {
        "Add two integers a and b."
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": { "a": {"type": "integer"}, "b": {"type": "integer"} },
            "required": ["a", "b"]
        })
    }
    async fn invoke(
        &self,
        args: serde_json::Value,
        _call: &CallContext,
    ) -> Result<String, ToolError> {
        let a = args["a"]
            .as_i64()
            .ok_or_else(|| ToolError::InvalidArguments("a".into()))?;
        let b = args["b"]
            .as_i64()
            .ok_or_else(|| ToolError::InvalidArguments("b".into()))?;
        Ok((a + b).to_string())
    }
}

const TOOL_CALL_SSE: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"add\",\"arguments\":\"{\\\"a\\\":2,\\\"b\\\":3}\"}}]}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":5,\"total_tokens\":105}}\n\n",
    "data: [DONE]\n\n"
);

const FINAL_SSE: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"The sum is 5.\"},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":200,\"completion_tokens\":10,\"total_tokens\":210}}\n\n",
    "data: [DONE]\n\n"
);

// A text-only reply that *announces* an action without performing it — the
// "announce the plan, then stop" shape the nudge is meant to catch.
const INTENT_SSE: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Sure! I'll add those two numbers for you.\"},\"finish_reason\":\"stop\"}]}\n\n",
    "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":50,\"completion_tokens\":10,\"total_tokens\":60}}\n\n",
    "data: [DONE]\n\n"
);

/// A text-only response (no tool calls) ends the turn immediately — the loop's
/// stop condition. This is exactly the behavior behind the "announced the plan
/// then stopped" case: when the model returns prose with no tool call, the loop
/// makes a single model call and hands control back rather than continuing. The
/// fix lives in the system prompt (see the lib unit test); the loop semantics
/// here are intentional and pinned by this regression guard.
#[tokio::test]
async fn text_only_response_ends_turn_after_one_call() {
    let mut server = mockito::Server::new_async().await;

    let m1 = server
        .mock("POST", "/chat/completions")
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(FINAL_SSE)
        // Exactly one model call: no tool call means no second round-trip.
        .expect(1)
        .create_async()
        .await;

    let client = OxenClient::new(server.url(), "sk-test", "claude-opus-4-8");
    let tools = ToolRegistry::new().with(Arc::new(AddTool));
    let store = Arc::new(HistoryStore::open_in_memory().unwrap());
    let session = store
        .create_session(&harness_store::SessionMeta {
            workspace: "/tmp/proj".into(),
            model: "claude-opus-4-8".into(),
            ..Default::default()
        })
        .unwrap();

    let config = AgentConfig {
        model: "claude-opus-4-8".into(),
        system_prompt: None,
        ..AgentConfig::default()
    };
    let mut agent = Agent::new(client, tools, store.clone(), session.clone(), config).unwrap();

    let mut events = Vec::new();
    let final_text = agent
        .run_turn("just say something", |e| events.push(e.clone()))
        .await
        .unwrap();

    m1.assert_async().await;

    assert_eq!(final_text, "The sum is 5.");
    // No tool ran — the turn stopped on the text-only reply.
    assert!(!events
        .iter()
        .any(|e| matches!(e, AgentEvent::ToolStart { .. })));

    // Only the user message and the single assistant reply were persisted.
    let stored = store.messages(&session).unwrap();
    let roles: Vec<&str> = stored.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, vec!["user", "assistant"]);
}

/// When the model returns a text-only reply that reads as an announced-but-
/// unperformed action ("I'll add those numbers…"), the loop nudges it once and
/// runs another round, so an intent-to-act doesn't silently end the turn. The
/// nudge is ephemeral — it never lands in the persisted transcript.
#[tokio::test]
async fn unfulfilled_intent_reply_nudges_once_then_continues() {
    let mut server = mockito::Server::new_async().await;

    // Scripted in order: intent-only prose -> (nudge) -> tool call -> final.
    let m1 = server
        .mock("POST", "/chat/completions")
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(INTENT_SSE)
        .expect(1)
        .create_async()
        .await;
    let m2 = server
        .mock("POST", "/chat/completions")
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(TOOL_CALL_SSE)
        .expect(1)
        .create_async()
        .await;
    let m3 = server
        .mock("POST", "/chat/completions")
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(FINAL_SSE)
        .expect(1)
        .create_async()
        .await;

    let client = OxenClient::new(server.url(), "sk-test", "claude-opus-4-8");
    let tools = ToolRegistry::new().with(Arc::new(AddTool));
    let store = Arc::new(HistoryStore::open_in_memory().unwrap());
    let session = store
        .create_session(&harness_store::SessionMeta {
            workspace: "/tmp/proj".into(),
            model: "claude-opus-4-8".into(),
            ..Default::default()
        })
        .unwrap();

    let config = AgentConfig {
        model: "claude-opus-4-8".into(),
        system_prompt: None,
        ..AgentConfig::default()
    };
    let mut agent = Agent::new(client, tools, store.clone(), session.clone(), config).unwrap();

    let mut events = Vec::new();
    let final_text = agent
        .run_turn("please add 2 and 3", |e| events.push(e.clone()))
        .await
        .unwrap();

    m1.assert_async().await;
    m2.assert_async().await;
    m3.assert_async().await;

    assert_eq!(final_text, "The sum is 5.");
    // The tool ultimately ran — the nudge got the model off the plan and acting.
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolStart { name, .. } if name == "add"
    )));

    // The ephemeral nudge is NOT persisted: the transcript shows the preamble
    // assistant message, then the tool-call assistant message, with no synthetic
    // user turn between them.
    let stored = store.messages(&session).unwrap();
    let roles: Vec<&str> = stored.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(
        roles,
        vec!["user", "assistant", "assistant", "tool", "assistant"]
    );
}

#[tokio::test]
async fn loop_calls_tool_then_returns_final_answer() {
    let mut server = mockito::Server::new_async().await;

    // Scripted in order: first request -> tool call, second -> final answer.
    let m1 = server
        .mock("POST", "/chat/completions")
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(TOOL_CALL_SSE)
        .expect(1)
        .create_async()
        .await;
    let m2 = server
        .mock("POST", "/chat/completions")
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(FINAL_SSE)
        .expect(1)
        .create_async()
        .await;

    let client = OxenClient::new(server.url(), "sk-test", "claude-opus-4-8");
    let tools = ToolRegistry::new().with(Arc::new(AddTool));
    let store = Arc::new(HistoryStore::open_in_memory().unwrap());
    let session = store
        .create_session(&harness_store::SessionMeta {
            workspace: "/tmp/proj".into(),
            model: "claude-opus-4-8".into(),
            ..Default::default()
        })
        .unwrap();

    let config = AgentConfig {
        model: "claude-opus-4-8".into(),
        system_prompt: None,
        ..AgentConfig::default()
    };
    let mut agent = Agent::new(client, tools, store.clone(), session.clone(), config).unwrap();

    let mut events = Vec::new();
    let final_text = agent
        .run_turn("please add 2 and 3", |e| events.push(e.clone()))
        .await
        .unwrap();

    m1.assert_async().await;
    m2.assert_async().await;

    assert_eq!(final_text, "The sum is 5.");

    // Tool activity surfaced to the caller.
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolStart { name, .. } if name == "add"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::ToolEnd { result, .. } if result == "5"
    )));
    assert!(events
        .iter()
        .any(|e| matches!(e, AgentEvent::Token(t) if t.contains("sum"))));

    // History persisted verbatim: user, assistant(tool_calls), tool, assistant(final).
    let stored = store.messages(&session).unwrap();
    let roles: Vec<&str> = stored.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, vec!["user", "assistant", "tool", "assistant"]);
    assert_eq!(stored[1]["tool_calls"][0]["function"]["name"], "add");
    assert_eq!(stored[2]["content"], "5");

    // Provider-reported input/output counts are captured once per model call.
    let usage = store.model_usage_breakdown().unwrap();
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0].model, "claude-opus-4-8");
    assert_eq!(usage[0].prompt_tokens, 300);
    assert_eq!(usage[0].completion_tokens, 15);
    assert_eq!(store.meta_get_i64("total_tokens_used").unwrap(), Some(315));
}

/// A model remembers nothing between calls. Each step has to be handed the
/// reasoning behind the last. It outlives a change of model, and a restart that
/// finds the model at another address, as a local server's is each time. No
/// other model is sent it.
#[tokio::test]
async fn each_step_is_handed_the_reasoning_behind_the_last() {
    let thought = r#"{"choices":[{"index":0,"delta":{"reasoning_content":"Add them."}}]}"#;
    let replies = [
        format!("data: {thought}\n\n{TOOL_CALL_SSE}"),
        FINAL_SSE.into(),
        FINAL_SSE.into(),
        FINAL_SSE.into(),
    ];
    let replies = std::sync::Mutex::new(replies.into_iter());
    let sent = Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
    let seen = sent.clone();
    let answer = Arc::new(move |request: &mockito::Request| -> Vec<u8> {
        let body = serde_json::from_slice(request.body().unwrap()).unwrap();
        seen.lock().unwrap().push(body);
        replies.lock().unwrap().next().unwrap().into()
    });
    let mut server = mockito::Server::new_async().await;
    let mut restarted = mockito::Server::new_async().await;
    for server in [&mut server, &mut restarted] {
        let answer = answer.clone();
        server
            .mock("POST", "/chat/completions")
            .with_header("content-type", "text/event-stream")
            .with_body_from_request(move |request| answer(request))
            .expect_at_least(1)
            .create_async()
            .await;
    }

    let store = Arc::new(HistoryStore::open_in_memory().unwrap());
    let session = store
        .create_session(&harness_store::SessionMeta::default())
        .unwrap();
    let config = AgentConfig {
        model: "deepseek-v4".into(),
        system_prompt: None,
        ..AgentConfig::default()
    };
    let client = |server: &mockito::Server, model: &str| OxenClient::new(server.url(), "k", model);
    let tools = || ToolRegistry::new().with(Arc::new(AddTool));
    let mut agent = Agent::new(
        client(&server, "deepseek-v4"),
        tools(),
        store.clone(),
        session.clone(),
        config.clone(),
    )
    .unwrap();
    agent.run_turn("add 2 and 3", |_| {}).await.unwrap();

    agent.set_client(client(&server, "claude-opus-5-6"));
    agent.set_model("claude-opus-5-6");
    agent.run_turn("are you sure?", |_| {}).await.unwrap();

    drop(agent);
    let client = client(&restarted, "deepseek-v4");
    let mut agent =
        Agent::resume_from_store(client, tools(), store.clone(), session.clone(), config).unwrap();
    agent.run_turn("check it", |_| {}).await.unwrap();

    let reasoning = |body: &serde_json::Value| -> Vec<String> {
        let messages = body["messages"].as_array().unwrap().iter();
        messages
            .filter_map(|m| Some(m.get("reasoning_content")?.as_str()?.to_owned()))
            .collect()
    };
    let sent = sent.lock().unwrap();
    let handed_back: Vec<_> = sent.iter().map(reasoning).collect();
    assert_eq!(
        handed_back,
        [vec![], vec!["Add them."], vec![], vec!["Add them."]]
    );

    let training = store.export_chat_completions(&[session], true).unwrap();
    let training: serde_json::Value = serde_json::from_str(&training).unwrap();
    assert_eq!(training["messages"][1]["reasoning"], "Add them.");
}

#[tokio::test]
async fn detached_agent_records_usage_in_parent_ledger() {
    let mut server = mockito::Server::new_async().await;
    let response = server
        .mock("POST", "/chat/completions")
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(FINAL_SSE)
        .expect(1)
        .create_async()
        .await;

    let store = Arc::new(HistoryStore::open_in_memory().unwrap());
    let session = store
        .create_session(&harness_store::SessionMeta {
            model: "claude-opus-4-8".into(),
            ..Default::default()
        })
        .unwrap();
    let base = Agent::new(
        OxenClient::new(server.url(), "sk-test", "claude-opus-4-8"),
        ToolRegistry::new(),
        store.clone(),
        session,
        AgentConfig {
            model: "claude-opus-4-8".into(),
            system_prompt: None,
            ..AgentConfig::default()
        },
    )
    .unwrap();

    let mut side = base.side_agent().unwrap();
    side.run_turn("review this", |_| {}).await.unwrap();
    response.assert_async().await;

    let usage = store.model_usage_breakdown().unwrap();
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0].prompt_tokens, 200);
    assert_eq!(usage[0].completion_tokens, 10);
    // ...and attributed to the session that spawned it, not to the side
    // agent's own (in-memory, never persisted) session id.
    let attributed = store.usage_for_session(base.session_id()).unwrap();
    assert_eq!(attributed.prompt_tokens, 200);
    assert_eq!(attributed.completion_tokens, 10);
    assert_eq!(
        store.usage_for_session(side.session_id()).unwrap(),
        harness_store::SessionUsage::default()
    );
}

// A model response that calls `run_shell` with a recursive delete — the shape
// the permission gate must intercept before execution.
const RM_CALL_SSE: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_rm\",\"type\":\"function\",\"function\":{\"name\":\"run_shell\",\"arguments\":\"{\\\"command\\\":\\\"rm -rf marker\\\"}\"}}]}}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
    "data: [DONE]\n\n"
);

/// An approver scripted to return one fixed decision, recording that it was
/// actually consulted.
struct ScriptedApprover {
    decision: harness_permissions::ApprovalDecision,
    consulted: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl harness_permissions::CommandApprover for ScriptedApprover {
    async fn approve(
        &self,
        _request: &harness_permissions::ApprovalRequest,
    ) -> Result<Option<harness_permissions::ApprovalDecision>, String> {
        self.consulted
            .store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(Some(self.decision.clone()))
    }
}

/// End to end through the real turn loop: a dangerous `run_shell` call is
/// intercepted by the permission gate, the approver decides, and a denial
/// reaches the model as the tool result without the command ever running —
/// while an approval lets it execute.
#[tokio::test]
async fn permission_gate_intercepts_dangerous_shell_calls_in_the_loop() {
    let harness_home = tempfile::tempdir().unwrap();
    std::env::set_var("OXEN_HARNESS_DIR", harness_home.path());

    for (decision, expect_deleted) in [
        (harness_permissions::ApprovalDecision::Deny, false),
        (harness_permissions::ApprovalDecision::AllowOnce, true),
    ] {
        let mut server = mockito::Server::new_async().await;
        let m1 = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(RM_CALL_SSE)
            .expect(1)
            .create_async()
            .await;
        let m2 = server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(FINAL_SSE)
            .expect(1)
            .create_async()
            .await;

        // A real workspace with a marker directory the command would delete.
        let workspace_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(workspace_dir.path().join("marker")).unwrap();
        let workspace = harness_tools::Workspace::new(workspace_dir.path()).unwrap();
        let tools = ToolRegistry::new().with_typed(harness_tools::shell::ShellTool::new(workspace));

        let approver = Arc::new(ScriptedApprover {
            decision: decision.clone(),
            consulted: std::sync::atomic::AtomicBool::new(false),
        });
        let gate = harness_permissions::PermissionGate::new(
            workspace_dir.path(),
            approver.clone() as Arc<dyn harness_permissions::CommandApprover>,
        );

        let client = OxenClient::new(server.url(), "sk-test", "claude-opus-4-8");
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = store
            .create_session(&harness_store::SessionMeta {
                workspace: workspace_dir.path().display().to_string(),
                model: "claude-opus-4-8".into(),
                ..Default::default()
            })
            .unwrap();
        let config = AgentConfig {
            model: "claude-opus-4-8".into(),
            system_prompt: None,
            permissions: Some(Arc::new(gate)),
            ..AgentConfig::default()
        };
        let mut agent = Agent::new(client, tools, store.clone(), session.clone(), config).unwrap();

        let mut events = Vec::new();
        agent
            .run_turn("clean up the build", |e| events.push(e.clone()))
            .await
            .unwrap();
        m1.assert_async().await;
        m2.assert_async().await;

        // The gate consulted the approver and emitted the approval bracket.
        assert!(approver.consulted.load(std::sync::atomic::Ordering::SeqCst));
        assert!(events
            .iter()
            .any(|e| matches!(e, AgentEvent::ApprovalPending { command, .. } if command == "rm -rf marker")));
        assert!(events
            .iter()
            .any(|e| matches!(e, AgentEvent::ApprovalResolved { .. })));

        let marker_exists = workspace_dir.path().join("marker").exists();
        assert_eq!(
            marker_exists, !expect_deleted,
            "decision {decision:?}: marker existence should be {}",
            !expect_deleted
        );

        // The tool result the model read reflects the decision.
        let stored = store.messages(&session).unwrap();
        let tool_result = stored
            .iter()
            .find(|m| m["role"] == "tool")
            .and_then(|m| m["content"].as_str().map(str::to_string))
            .unwrap_or_default();
        if expect_deleted {
            assert!(tool_result.contains("exit_code: 0"), "got: {tool_result}");
        } else {
            assert!(tool_result.contains("declined"), "got: {tool_result}");
        }
    }
    std::env::remove_var("OXEN_HARNESS_DIR");
}

/// A tool that takes a fixed time and echoes its `tag` — for observing
/// whether shared calls in one reply overlap.
/// Proves scheduling without timing: the two shared calls meet at a
/// two-party barrier, which only opens if they run at the same time, and the
/// exclusive call records whether anything else was in flight beside it.
struct WaveTool {
    exclusive: bool,
    barrier: Arc<tokio::sync::Barrier>,
    in_flight: Arc<AtomicUsize>,
    exclusive_overlapped: Arc<AtomicBool>,
}

#[async_trait]
impl Tool for WaveTool {
    fn name(&self) -> &str {
        if self.exclusive {
            "wave_exclusive"
        } else {
            "wave"
        }
    }
    fn description(&self) -> &str {
        "Join the wave, then echo the tag."
    }
    fn parameters_schema(&self) -> serde_json::Value {
        serde_json::json!({ "type": "object", "properties": { "tag": {"type": "string"} } })
    }
    fn concurrency(&self) -> harness_tools::Concurrency {
        if self.exclusive {
            harness_tools::Concurrency::Exclusive
        } else {
            harness_tools::Concurrency::Shared
        }
    }
    async fn invoke(
        &self,
        args: serde_json::Value,
        _call: &CallContext,
    ) -> Result<String, ToolError> {
        let others = self.in_flight.fetch_add(1, Ordering::SeqCst);
        if self.exclusive {
            if others > 0 {
                self.exclusive_overlapped.store(true, Ordering::SeqCst);
            }
            tokio::task::yield_now().await;
        } else {
            // Run one at a time, the first call would wait here forever.
            tokio::time::timeout(std::time::Duration::from_secs(5), self.barrier.wait())
                .await
                .map_err(|_| ToolError::Execution("shared calls ran one at a time".into()))?;
        }
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        Ok(format!("done:{}", args["tag"].as_str().unwrap_or("")))
    }
}

/// One reply carrying three calls: two shared and one exclusive.
fn three_call_sse() -> String {
    let call = |index: usize, id: &str, name: &str, tag: &str| {
        let args = serde_json::json!({ "tag": tag }).to_string();
        let chunk = serde_json::json!({
            "choices": [{ "index": 0, "delta": { "tool_calls": [{
                "index": index, "id": id, "type": "function",
                "function": { "name": name, "arguments": args }
            }]}}]
        });
        format!("data: {chunk}\n\n")
    };
    format!(
        "{}{}{}data: {{\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n",
        call(0, "call_a", "wave", "a"),
        call(1, "call_b", "wave", "b"),
        call(2, "call_c", "wave_exclusive", "c"),
    )
}

#[tokio::test]
async fn shared_tool_calls_in_one_reply_overlap_and_results_keep_call_order() {
    let mut server = mockito::Server::new_async().await;
    let m1 = server
        .mock("POST", "/chat/completions")
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(three_call_sse())
        .expect(1)
        .create_async()
        .await;
    let m2 = server
        .mock("POST", "/chat/completions")
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(FINAL_SSE)
        .expect(1)
        .create_async()
        .await;

    let client = OxenClient::new(server.url(), "sk-test", "claude-opus-4-8");
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let in_flight = Arc::new(AtomicUsize::new(0));
    let exclusive_overlapped = Arc::new(AtomicBool::new(false));
    let wave = |exclusive| WaveTool {
        exclusive,
        barrier: barrier.clone(),
        in_flight: in_flight.clone(),
        exclusive_overlapped: exclusive_overlapped.clone(),
    };
    let tools = ToolRegistry::new()
        .with(Arc::new(wave(false)))
        .with(Arc::new(wave(true)));
    let store = Arc::new(HistoryStore::open_in_memory().unwrap());
    let session = store
        .create_session(&harness_store::SessionMeta {
            workspace: "/tmp/proj".into(),
            model: "claude-opus-4-8".into(),
            ..Default::default()
        })
        .unwrap();
    let config = AgentConfig {
        model: "claude-opus-4-8".into(),
        system_prompt: None,
        ..AgentConfig::default()
    };
    let mut agent = Agent::new(client, tools, store.clone(), session.clone(), config).unwrap();

    let mut events = Vec::new();
    agent
        .run_turn("go", |e| events.push(e.clone()))
        .await
        .unwrap();
    m1.assert_async().await;
    m2.assert_async().await;

    // The shared pair got through the barrier together (else their results
    // below would be errors), and the exclusive call ran alone.
    assert!(
        !exclusive_overlapped.load(Ordering::SeqCst),
        "the exclusive call ran beside the shared ones"
    );

    // Every call started before any of the wave ended, and each end is
    // paired to its start by call id.
    let starts: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::ToolStart { call_id, .. } => Some(call_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(starts, vec!["call_a", "call_b", "call_c"]);
    let first_end = events
        .iter()
        .position(|e| matches!(e, AgentEvent::ToolEnd { .. }))
        .unwrap();
    let second_start = events
        .iter()
        .position(|e| matches!(e, AgentEvent::ToolStart { call_id, .. } if call_id == "call_b"))
        .unwrap();
    assert!(
        second_start < first_end,
        "the second shared call waited for the first"
    );

    // The transcript pairs results with calls in the order the model made them.
    let stored = store.messages(&session).unwrap();
    let tool_msgs: Vec<(&str, &str)> = stored
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| {
            (
                m["tool_call_id"].as_str().unwrap(),
                m["content"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        tool_msgs,
        vec![
            ("call_a", "done:a"),
            ("call_b", "done:b"),
            ("call_c", "done:c")
        ]
    );
}

/// A model that schedules a check-in and says it will come back with the
/// result has done its work: the delivery will wake it. Nudging it as an
/// unfulfilled "I'll…" sent it round again to schedule a duplicate.
#[tokio::test]
async fn a_scheduled_check_in_ends_the_turn_without_an_intent_nudge() {
    let mut server = mockito::Server::new_async().await;
    let schedule = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c1\",\"type\":\"function\",\"function\":{\"name\":\"run_shell\",\"arguments\":\"{\\\"command\\\":\\\"sleep 30 && echo done\\\"}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let announce = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Now I'll go ahead and look at the results then.\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let first = server
        .mock("POST", "/chat/completions")
        .match_request(|r| {
            !String::from_utf8_lossy(r.body().unwrap()).contains("scheduled check-in")
        })
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(schedule)
        .expect(1)
        .create_async()
        .await;
    let second = server
        .mock("POST", "/chat/completions")
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(announce)
        .expect(1)
        .create_async()
        .await;
    let dir = tempfile::tempdir().unwrap();
    let workspace = harness_tools::Workspace::new(dir.path()).unwrap();
    let tools = ToolRegistry::default_for_workspace(workspace);
    let background = tools.background_tasks().cloned().unwrap();
    let store = Arc::new(HistoryStore::open_in_memory().unwrap());
    let session = store
        .create_session(&harness_store::SessionMeta {
            workspace: dir.path().display().to_string(),
            model: "m".into(),
            ..Default::default()
        })
        .unwrap();
    let config = AgentConfig {
        system_prompt: None,
        ..AgentConfig::default()
    };
    let mut agent = Agent::new(
        OxenClient::new(server.url(), "k", "m"),
        tools,
        store,
        session,
        config,
    )
    .unwrap();
    let mut nudged = false;
    let out = agent
        .run_turn("watch the sweep", |e| {
            nudged |= matches!(e, AgentEvent::Nudged { .. })
        })
        .await
        .unwrap();
    assert_eq!(out, "Now I'll go ahead and look at the results then.");
    assert!(!nudged, "no intent nudge while the check-in is pending");
    first.assert_async().await;
    second.assert_async().await;
    assert_eq!(background.running_count().await, 1);
    background.kill(1).await.unwrap();
}
