//! The verifier must reject unfinished work even when the agent reports success.
use super::*;

#[test]
fn completed_evals_leave_distinct_bench_summaries_even_when_a_grade_failed() {
    let dir = tempfile::tempdir().unwrap();
    let totals = Totals {
        tasks: 1,
        attempts: 2,
        passed: 1,
        missing_cost: true,
        ..Totals::default()
    };
    let summary = totals.report();
    for _ in 0..2 {
        save_bench(dir.path(), "editing-v1", "model", None, None, &summary).unwrap();
    }
    let entries: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
    assert_eq!(entries.len(), 2);
    for entry in entries {
        let path = entry.unwrap().path();
        assert_eq!(path.extension().unwrap(), "json");
        let run: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(run["kind"], "eval");
        assert_eq!(run["summary"]["passed"], 1);
        assert_eq!(run["summary"]["attempts"], 2);
        assert!(run["summary"]["estimated_usd"].is_null());
        assert!(run.get("trials").is_none());
    }
    let blocked = dir.path().join("blocked");
    fs::write(&blocked, "").unwrap();
    let err = save_bench(&blocked, "editing-v1", "model", None, None, &summary).unwrap_err();
    assert!(err.to_string().contains("blocked"));
}

#[test]
fn catalog_has_thirty_distinct_tasks_with_real_changes() {
    let tasks = catalog().unwrap();
    let names: std::collections::HashSet<_> = tasks.iter().map(|t| &t.id).collect();
    assert_eq!(names.len(), 30);
    assert_eq!(names.len(), tasks.len());
    for task in tasks {
        assert!(!task.prompt.trim().is_empty());
        assert!(!task.after.is_empty());
        for (path, expected) in &task.after {
            assert_ne!(task.before.get(path), Some(expected), "{}", task.id);
        }
    }
}

#[test]
fn distant_settings_exercise_the_sparse_read_path() {
    let task = catalog()
        .unwrap()
        .into_iter()
        .find(|task| task.id == "sparse-table")
        .unwrap();
    let before = &task.before["settings.txt"];
    let after = &task.after["settings.txt"];
    assert_eq!(before.lines().count(), 1_000);
    let changed: Vec<_> = before
        .lines()
        .zip(after.lines())
        .filter_map(|(a, b)| (a != b).then_some(b))
        .collect();
    assert_eq!(changed, ["k12=on", "k413=on", "k992=on"]);
}

#[test]
fn checker_requires_the_right_files_and_preserves_unrelated_work() {
    let fixture = Task {
        id: "unit".into(),
        prompt: "fix".into(),
        before: [("src/a".into(), "old".into()), ("b".into(), "keep".into())].into(),
        after: [
            ("src/a".into(), "new".into()),
            ("docs/c".into(), "added".into()),
        ]
        .into(),
    };
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    seed(root, &fixture.before).unwrap();
    assert!(fixture.grade(root).unwrap().is_some());
    seed(root, &fixture.after).unwrap();
    assert!(fixture.grade(root).unwrap().is_none());
    std::fs::write(root.join(".hidden"), "oops").unwrap();
    assert_eq!(fixture.grade(root).unwrap(), Some(Mismatch::UnexpectedFile));
    std::fs::remove_file(root.join(".hidden")).unwrap();
    std::fs::write(root.join("b"), "clobbered").unwrap();
    assert_eq!(fixture.grade(root).unwrap(), Some(Mismatch::CollateralEdit));
    std::fs::write(root.join("b"), "keep").unwrap();
    std::fs::write(root.join("src/a"), "incorrect").unwrap();
    assert_eq!(
        fixture.grade(root).unwrap(),
        Some(Mismatch::Content { first_line: 1 })
    );
    std::fs::remove_file(root.join("src/a")).unwrap();
    assert_eq!(fixture.grade(root).unwrap(), Some(Mismatch::MissingFile));
}

#[test]
fn repeated_reads_count_once_per_repeat_and_reset_after_a_change() {
    let mut events = Metrics::default();
    let read = |args: &str| AgentEvent::ToolStart {
        call_id: "c".into(),
        name: "read_file".into(),
        arguments: args.into(),
    };
    events.observe(&read(r#"{"path":"a","offset":1}"#));
    events.observe(&read(r#"{"offset":1,"path":"a"}"#));
    events.observe(&read(r#"{"offset":2,"path":"a"}"#));
    events.observe(&AgentEvent::ToolEnd {
        failed: false,
        call_id: "x".into(),
        name: "edit_file".into(),
        result: "tool error: no match".into(),
    });
    events.observe(&read(r#"{"path":"a","offset":1}"#));
    events.observe(&AgentEvent::ToolEnd {
        failed: false,
        call_id: "x".into(),
        name: "edit_file".into(),
        result: "edited a".into(),
    });
    events.observe(&read(r#"{"path":"a","offset":1}"#));
    assert_eq!(events.repeated_reads, 2);
    assert_eq!(events.tool_errors, 1);
}

#[test]
fn trial_usage_includes_compaction_and_refuses_to_guess_a_missing_tier_rate() {
    let store = HistoryStore::open_in_memory().unwrap();
    let session = store.create_session(&SessionMeta::default()).unwrap();
    let detail = |kind| harness_store::UsageDetail {
        session_id: &session,
        kind,
        cached_prompt_tokens: 900,
        cache_write_tokens: 80,
        ..Default::default()
    };
    store
        .record_model_usage_detailed("model", "oxen_cloud", 983, 20, &detail("turn"))
        .unwrap();
    store
        .record_model_usage_detailed("other", "oxen_cloud", 983, 20, &detail("summary"))
        .unwrap();
    let rate = ModelPricing {
        input_cost_per_token: 0.001,
        output_cost_per_token: 0.002,
        cached_input_cost_per_token: Some(0.0001),
    };
    let mut rates = BTreeMap::from([("model".into(), rate)]);
    let usage = trial_usage(&store, &session, &rates).unwrap();
    assert_eq!(usage.prompt_tokens, 1966);
    assert_eq!(usage.completion_tokens, 40);
    assert_eq!(usage.cached_tokens, 1800);
    assert_eq!(usage.cache_write_tokens, 160);
    assert!(usage.estimated_usd.is_none());
    rates.insert("other".into(), rate);
    let usage = trial_usage(&store, &session, &rates).unwrap();
    assert!((usage.estimated_usd.unwrap() - 0.466).abs() < 1e-9);
}

#[test]
fn summary_prices_failed_attempts_and_distinguishes_first_from_always() {
    let mut totals = Totals::default();
    let attempt = |passed, stop, cost| Trial {
        task: "fixture",
        attempt: 1,
        passed,
        mismatch: None,
        escalated: false,
        stop,
        elapsed_ms: 10,
        rounds: 2,
        usage: TrialUsage {
            prompt_tokens: 100,
            completion_tokens: 10,
            cached_tokens: 90,
            cache_write_tokens: 0,
            estimated_usd: cost,
        },
        metrics: Metrics::default(),
    };
    let ok = || attempt(true, Stop::Completed, Some(0.04));
    let fail = || attempt(false, Stop::Completed, Some(0.02));
    totals.add(&[ok(), ok(), ok()]);
    totals.add(&[fail(), ok(), fail()]);
    totals.add(&[ok(), fail(), attempt(true, Stop::TokenBudget, Some(0.04))]);
    let report = totals.report();
    assert_eq!(report["first_passes"], 2);
    assert_eq!(report["all_passes"], 1);
    assert_eq!(report["any_passes"], 3);
    assert_eq!(report["passed"], 6);
    assert_eq!(report["attempts"], 9);
    assert_eq!(report["completed_passes"], 5);
    assert_eq!(report["stops"]["token_budget"], 1);
    assert_eq!(report["stops"]["completed"], 8);
    assert_eq!(report["prompt_tokens"], 900);
    assert_eq!(report["completion_tokens"], 90);
    assert_eq!(report["cached_tokens"], 810);
    assert_eq!(report["elapsed_ms"], 90);
    assert!((report["estimated_usd_per_pass"].as_f64().unwrap() - 0.05).abs() < 1e-9);
    totals.add(&[attempt(false, Stop::Timeout, None)]);
    assert!(totals.report()["estimated_usd_per_pass"].is_null());
    assert!(Totals::default().report()["estimated_usd_per_pass"].is_null());
}

fn test_endpoint(server: &mockito::Server) -> endpoint::Endpoint {
    endpoint::Endpoint {
        client: harness_llm::OxenClient::new(server.url(), "test-key", "test"),
        model: "test".into(),
        context_window: Some(8192),
        local_server: None,
    }
}

#[tokio::test]
async fn a_stuck_model_has_a_distinct_stop_reason_even_if_the_files_pass() {
    let task = catalog()
        .unwrap()
        .into_iter()
        .find(|t| t.id == "empty-file")
        .unwrap();
    let mut server = mockito::Server::new_async().await;
    let call = |name: &str, args: Value| {
        let chunk = json!({"choices":[{"index":0,"finish_reason":"tool_calls","delta":{"tool_calls":[
            {"index":0,"id":"t","function":{"name":name,"arguments":args.to_string()}}
        ]}}]});
        format!("data: {chunk}\n\ndata: [DONE]\n\n")
    };
    let read = server
        .mock("POST", "/chat/completions")
        .with_header("content-type", "text/event-stream")
        .with_body(call("read_file", json!({"path":"VERSION"})))
        .expect(1)
        .create_async()
        .await;
    let write = server
        .mock("POST", "/chat/completions")
        .with_header("content-type", "text/event-stream")
        .with_body(call(
            "write_file",
            json!({"path":"VERSION","contents":"1.0.0\n"}),
        ))
        .expect(1)
        .create_async()
        .await;
    let stuck = server
        .mock("POST", "/chat/completions")
        .with_header("content-type", "text/event-stream")
        .with_body(call("read_file", json!({"path":"VERSION"})))
        .expect(harness_agent::loopguard::STOP_AFTER as usize)
        .create_async()
        .await;
    let endpoint = test_endpoint(&server);
    let attempt = trial(&task, &endpoint, None, &BTreeMap::new(), 1, None)
        .await
        .unwrap();
    read.assert_async().await;
    write.assert_async().await;
    stuck.assert_async().await;
    assert!(attempt.passed);
    assert_eq!(attempt.stop, Stop::ToolLoop);
    let mut totals = Totals::default();
    totals.add(&[attempt]);
    let report = totals.report();
    assert_eq!(report["completed_passes"], 0);
    assert_eq!(report["stops"]["tool_loop"], 1);
    assert_eq!(
        report["repeated_reads"],
        harness_agent::loopguard::STOP_AFTER - 1
    );
}

#[tokio::test]
async fn a_claim_of_success_needs_an_actual_fix_and_each_trial_starts_clean() {
    let task = catalog()
        .unwrap()
        .into_iter()
        .find(|t| t.id == "inclusive-bound")
        .unwrap();
    let mut server = mockito::Server::new_async().await;
    let reply = |delta: Value, finish: &str| {
        let chunk = json!({"choices":[{"index":0, "delta":delta, "finish_reason":finish}]});
        format!("data: {chunk}\n\ndata: [DONE]\n\n")
    };
    let calls = json!({"tool_calls": [
        {"index": 0, "id": "r", "function": {
            "name": "read_file",
            "arguments": r#"{"path":"src/range.rs"}"#
        }},
        {"index": 1, "id": "e", "function": {
            "name": "edit_file",
            "arguments": r#"{"path":"src/range.rs","old_string":"1..last","new_string":"1..=last"}"#
        }}
    ]});
    let fix = server
        .mock("POST", "/chat/completions")
        .match_request(|r| {
            let req: Value = serde_json::from_slice(r.body().unwrap()).unwrap();
            let names: Vec<_> = req["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["function"]["name"].as_str().unwrap())
                .collect();
            names
                == [
                    "edit_file",
                    "find_files",
                    "read_file",
                    "retrieve_original",
                    "search_files",
                    "write_file",
                ]
                && !req["messages"].to_string().contains("(1..=last)")
        })
        .with_header("content-type", "text/event-stream")
        .with_body(reply(calls, "tool_calls"))
        .expect(1)
        .create_async()
        .await;
    let claim = server
        .mock("POST", "/chat/completions")
        .with_header("content-type", "text/event-stream")
        .with_body(reply(json!({"content":"Fixed and verified."}), "stop"))
        .expect(2)
        .create_async()
        .await;
    let endpoint = test_endpoint(&server);
    let rates = BTreeMap::new();
    let first = trial(&task, &endpoint, None, &rates, 1, None)
        .await
        .unwrap();
    assert!(first.passed);
    assert_eq!(first.metrics.tool_calls, 2);
    assert_eq!(first.metrics.tool_sequence, ["read_file", "edit_file"]);
    assert_eq!(first.stop, Stop::Completed);
    assert!(first.usage.prompt_tokens > 0);
    assert!(first.usage.estimated_usd.is_none());
    let next = trial(&task, &endpoint, None, &rates, 2, None)
        .await
        .unwrap();
    assert!(!next.passed);
    assert_eq!(next.metrics.tool_calls, 0);
    fix.assert_async().await;
    claim.assert_async().await;
}

#[test]
fn workflow_fixtures_grade_the_entire_workspace() {
    let tasks = workflows::tasks();
    assert!(tasks.len() >= 4);
    let mut ids = HashSet::new();
    for task in tasks {
        assert!(ids.insert(task.id.clone()));
        let dir = tempfile::tempdir().unwrap();
        seed(dir.path(), &task.before).unwrap();
        assert!(task.grade(dir.path()).unwrap().is_some());
        seed(dir.path(), &task.after).unwrap();
        assert!(task.grade(dir.path()).unwrap().is_none());
        std::fs::write(dir.path().join("extra"), "unrequested").unwrap();
        assert!(task.grade(dir.path()).unwrap().is_some());
    }
}

#[tokio::test]
async fn an_incorrect_draft_escalates_once_without_showing_the_expected_files() {
    let mut task = catalog()
        .unwrap()
        .into_iter()
        .find(|t| t.id == "empty-file")
        .unwrap();
    task.after
        .insert("VERSION".into(), "SECRET_EXPECTATION".into());
    let mut server = mockito::Server::new_async().await;
    let response = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Done.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let mut mocks = Vec::new();
    for model in ["draft", "test"] {
        mocks.push(
            server
                .mock("POST", "/chat/completions")
                .match_request(move |r| {
                    let body: Value = serde_json::from_slice(r.body().unwrap()).unwrap();
                    body["model"] == model
                        && (model == "draft"
                            || body["messages"]
                                .to_string()
                                .contains("independent file check failed"))
                        && !body["messages"].to_string().contains("SECRET_EXPECTATION")
                })
                .with_header("content-type", "text/event-stream")
                .with_body(response)
                .expect(1)
                .create_async()
                .await,
        );
    }
    let a = trial(
        &task,
        &test_endpoint(&server),
        None,
        &BTreeMap::new(),
        1,
        Some("draft"),
    )
    .await
    .unwrap();
    assert!(a.escalated && !a.passed);
    assert_eq!(a.rounds, 2);
    for m in mocks {
        m.assert_async().await;
    }
}
