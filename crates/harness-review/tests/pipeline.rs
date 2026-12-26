//! End-to-end pipeline test: two steps against a mock model endpoint, proving
//! each step runs on an isolated side agent, step 1's reply reaches step 2 via
//! `{{previous}}`, the session transcript stays untouched, and the final reply
//! parses into findings.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use harness_agent::fleet::FleetEvent;
use harness_agent::{Agent, AgentConfig};
use harness_llm::OxenClient;
use harness_review::{
    ReviewConfig, ReviewEvent, ReviewRunner, ReviewStep, ReviewTarget, StepAgent,
};
use harness_store::{HistoryStore, SessionMeta};
use harness_tools::ToolRegistry;

/// SSE body for a plain prose reply.
fn sse_prose(text: &str) -> String {
    let chunk = serde_json::json!({
        "choices": [{ "index": 0, "delta": { "content": text }, "finish_reason": "stop" }]
    });
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

/// A committed git repo with one pending edit; skips the test when git is
/// unavailable in the environment.
fn dirty_repo() -> Option<(tempfile::TempDir, std::path::PathBuf)> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let run = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(&root)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|_| ())
    };
    run(&["init", "-q"])?;
    run(&["config", "user.email", "t@t"])?;
    run(&["config", "user.name", "t"])?;
    std::fs::write(root.join("a.rs"), "fn main() {}\n").unwrap();
    run(&["add", "."])?;
    run(&["commit", "-q", "-m", "init"])?;
    std::fs::write(root.join("a.rs"), "fn main() { edited(); }\n").unwrap();
    Some((dir, root))
}

fn agent(url: &str, workspace: &Path) -> (Agent, Arc<HistoryStore>, String) {
    let store = Arc::new(HistoryStore::open_in_memory().unwrap());
    let session = store
        .create_session(&SessionMeta {
            workspace: workspace.display().to_string(),
            model: "claude-opus-4-8".into(),
            ..Default::default()
        })
        .unwrap();
    let client = OxenClient::new(url, "key", "claude-opus-4-8");
    let agent = Agent::new(
        client,
        ToolRegistry::new(),
        store.clone(),
        session.clone(),
        AgentConfig::default(),
    )
    .unwrap();
    (agent, store, session)
}

#[tokio::test]
async fn two_steps_chain_previous_output_and_yield_parsed_findings() {
    let Some((_dir, root)) = dirty_repo() else {
        return;
    };
    let mut server = mockito::Server::new_async().await;

    // Step 2's request embeds step 1's reply via {{previous}} — match on that
    // marker so the mocks can't be served out of order.
    let report_json = r#"{"findings":[{"title":"Fix edited()","file":"a.rs","line":1,"priority":1,"verdict":"CONFIRMED","body":"edited() is undefined.","failure_scenario":"any run → compile error"}],"overall_correctness":"incorrect","overall_explanation":"One confirmed bug."}"#;
    let step2 = server
        .mock("POST", "/chat/completions")
        .match_body(mockito::Matcher::Regex("CANDIDATE-MARKER-7".into()))
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(sse_prose(report_json))
        .expect(1)
        .create_async()
        .await;
    let step1 = server
        .mock("POST", "/chat/completions")
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(sse_prose("CANDIDATE-MARKER-7: a.rs:1 looks wrong"))
        .expect(1)
        .create_async()
        .await;

    let config = ReviewConfig {
        steps: vec![
            ReviewStep {
                name: "find".into(),
                prompt: "Find problems in:\n{{diff}}".into(),
                agents: Vec::new(),
                stage: None,
            },
            ReviewStep {
                name: "report".into(),
                prompt: "Report on these candidates:\n{{previous}}".into(),
                agents: Vec::new(),
                stage: None,
            },
        ],
        max_findings: 5,
        max_parallel: 2,
    };

    let (agent, store, session) = agent(&server.url(), &root);
    let before = store.messages(&session).unwrap().len();

    let mut step_names = Vec::new();
    let report = ReviewRunner::new(config, ReviewTarget::Uncommitted, &root)
        .run(&agent, |event| {
            if let ReviewEvent::StepStarted { name, .. } = event {
                step_names.push(name.clone());
            }
        })
        .await
        .unwrap();

    step1.assert_async().await;
    step2.assert_async().await;
    assert_eq!(step_names, ["find", "report"]);
    assert!(report.parsed);
    assert_eq!(report.findings.len(), 1);
    assert_eq!(report.findings[0].location(), "a.rs:1");

    // The pipeline ran entirely on side agents: the session is untouched.
    assert_eq!(store.messages(&session).unwrap().len(), before);
}

#[tokio::test]
async fn a_lineup_puts_finding_and_verifying_on_their_own_models() {
    let Some((_dir, root)) = dirty_repo() else {
        return;
    };
    let mut server = mockito::Server::new_async().await;
    let reply = |server: &mut mockito::Server, model: &str, marker: &str, text: &str| {
        server
            .mock("POST", "/chat/completions")
            .match_body(mockito::Matcher::AllOf(vec![
                mockito::Matcher::Regex(format!(r#""model":"{model}""#)),
                mockito::Matcher::Regex(marker.to_string()),
            ]))
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(sse_prose(text))
            .expect(1)
    };
    let report_json =
        r#"{"findings":[],"overall_correctness":"correct","overall_explanation":"Nothing real."}"#;
    // Each step's prompt carries the step before it, so the mocks can only
    // be served in order, and each only by the model its stage names.
    let find = reply(&mut server, "finder", "STEP-FIND", "CANDIDATE-A")
        .create_async()
        .await;
    let verify = reply(
        &mut server,
        "checker",
        "STEP-VERIFY[^\"]*CANDIDATE-A",
        "CHECKED-B",
    )
    .create_async()
    .await;
    let report = reply(
        &mut server,
        "finder",
        "STEP-REPORT[^\"]*CHECKED-B",
        report_json,
    )
    .create_async()
    .await;

    let step = |name: &str, marker: &str| ReviewStep {
        name: name.into(),
        prompt: format!("{marker} {{{{previous}}}}"),
        agents: Vec::new(),
        stage: None,
    };
    let config = ReviewConfig {
        steps: vec![
            step("find", "STEP-FIND"),
            step("verify", "STEP-VERIFY"),
            step("report", "STEP-REPORT"),
        ],
        max_findings: 5,
        max_parallel: 2,
    };
    let stage = |stage: &str, model: &str| harness_agent::StageModel {
        stage: stage.into(),
        model: model.into(),
        effort: None,
        tier: None,
    };
    let (agent, store, session) = agent(&server.url(), &root);
    ReviewRunner::new(config, ReviewTarget::Uncommitted, &root)
        .with_models(harness_review::ReviewModels {
            review: stage("review", "finder"),
            verify: stage("verify", "checker"),
        })
        .run(&agent, |_| {})
        .await
        .unwrap();
    find.assert_async().await;
    verify.assert_async().await;
    report.assert_async().await;

    // The ledger says which stage spent what, on the chat that ran it.
    let calls = store
        .usage_calls(&harness_store::UsageFilter {
            tree: Some(&session),
            ..Default::default()
        })
        .unwrap();
    let seen: Vec<(&str, &str)> = calls
        .iter()
        .map(|c| (c.stage.as_str(), c.model.as_str()))
        .collect();
    assert_eq!(
        seen,
        [
            ("review", "finder"),
            ("verify", "checker"),
            ("review", "finder")
        ]
    );
}

#[tokio::test]
async fn a_stopped_fan_out_step_reports_the_stop_rather_than_an_all_failed_fleet() {
    let Some((_dir, root)) = dirty_repo() else {
        return;
    };
    // Unroutable endpoint: no lane may reach the network. A pre-cancelled
    // review stops every lane before its first call, so every outcome is a
    // stopped-but-not-errored lane — which used to be mistaken for "every
    // lane failed" and panicked looking for an error to surface.
    let config = ReviewConfig {
        steps: vec![
            ReviewStep {
                name: "find".into(),
                prompt: String::new(),
                agents: vec![
                    StepAgent {
                        name: "left".into(),
                        prompt: "inspect\n{{diff}}".into(),
                    },
                    StepAgent {
                        name: "right".into(),
                        prompt: "inspect\n{{diff}}".into(),
                    },
                ],
                stage: None,
            },
            ReviewStep {
                name: "report".into(),
                prompt: "Combine:\n{{previous}}".into(),
                agents: Vec::new(),
                stage: None,
            },
        ],
        max_findings: 5,
        max_parallel: 2,
    };
    let (agent, _store, _session) = agent("http://127.0.0.1:1/api/ai", &root);
    let cancel = tokio_util::sync::CancellationToken::new();
    cancel.cancel();
    let mut lanes_completed = Vec::new();
    let result = ReviewRunner::new(config, ReviewTarget::Uncommitted, &root)
        .with_cancel(cancel)
        .run(&agent, |event| {
            if let ReviewEvent::Fleet(FleetEvent::TaskCompleted { ok, summary, .. }) = event {
                lanes_completed.push((*ok, summary.clone()));
            }
        })
        .await;

    assert!(
        matches!(result, Err(harness_review::ReviewError::Cancelled { .. })),
        "a stopped review is reported as stopped, got {result:?}"
    );
    assert_eq!(lanes_completed.len(), 2);
    for (ok, summary) in &lanes_completed {
        assert!(!ok, "a stopped lane did not finish its task");
        assert!(summary.contains("cancelled"), "{summary}");
    }
}

#[tokio::test]
async fn a_fan_out_step_runs_agents_in_parallel_and_combines_their_outputs() {
    let Some((_dir, root)) = dirty_repo() else {
        return;
    };
    let mut server = mockito::Server::new_async().await;

    // Two parallel finders, disambiguated by markers in their prompts; the
    // report step's request must carry BOTH lanes' replies via {{previous}}.
    let left = server
        .mock("POST", "/chat/completions")
        .match_body(mockito::Matcher::Regex("LANE-LEFT".into()))
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(sse_prose("LEFT-CANDIDATE at a.rs:1"))
        .expect(1)
        .create_async()
        .await;
    let right = server
        .mock("POST", "/chat/completions")
        .match_body(mockito::Matcher::Regex("LANE-RIGHT".into()))
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(sse_prose("RIGHT-CANDIDATE at a.rs:1"))
        .expect(1)
        .create_async()
        .await;
    let report_mock = server
        .mock("POST", "/chat/completions")
        .match_body(mockito::Matcher::AllOf(vec![
            mockito::Matcher::Regex("LEFT-CANDIDATE".into()),
            mockito::Matcher::Regex("RIGHT-CANDIDATE".into()),
            // Lanes arrive labeled, in agent order, under ### headings.
            mockito::Matcher::Regex("### left[\\s\\S]*### right".into()),
        ]))
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(sse_prose(
            r#"{"findings":[],"overall_correctness":"correct"}"#,
        ))
        .expect(1)
        .create_async()
        .await;

    let config = ReviewConfig {
        steps: vec![
            ReviewStep {
                name: "find".into(),
                prompt: String::new(),
                agents: vec![
                    StepAgent {
                        name: "left".into(),
                        prompt: "LANE-LEFT: inspect\n{{diff}}".into(),
                    },
                    StepAgent {
                        name: "right".into(),
                        prompt: "LANE-RIGHT: inspect\n{{diff}}".into(),
                    },
                ],
                stage: None,
            },
            ReviewStep {
                name: "report".into(),
                prompt: "Combine:\n{{previous}}".into(),
                agents: Vec::new(),
                stage: None,
            },
        ],
        max_findings: 5,
        max_parallel: 2,
    };

    let (agent, _store, _session) = agent(&server.url(), &root);
    let mut lanes_started = Vec::new();
    let mut lanes_completed = Vec::new();
    let mut fan_out_step_agents = Vec::new();
    let mut total_tokens = 0usize;
    let report = ReviewRunner::new(config, ReviewTarget::Uncommitted, &root)
        .run(&agent, |event| match event {
            ReviewEvent::StepStarted { agents, name, .. } if name == "find" => {
                fan_out_step_agents = agents.clone();
            }
            ReviewEvent::Fleet(FleetEvent::TaskStarted { label, .. }) => {
                lanes_started.push(label.clone())
            }
            ReviewEvent::Fleet(FleetEvent::TaskCompleted { label, ok, .. }) => {
                lanes_completed.push((label.clone(), *ok))
            }
            ReviewEvent::Completed { tokens_used, .. } => total_tokens = *tokens_used,
            _ => {}
        })
        .await
        .unwrap();

    left.assert_async().await;
    right.assert_async().await;
    report_mock.assert_async().await;

    assert_eq!(fan_out_step_agents, ["left", "right"]);
    assert_eq!(lanes_started.len(), 2);
    assert_eq!(lanes_completed.len(), 2);
    assert!(lanes_completed.iter().all(|(_, ok)| *ok));
    assert!(report.parsed);
    assert!(total_tokens > 0, "fleet tokens roll into the review total");
}
