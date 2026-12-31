//! The wire contract, pinned as exact JSON. These tests are the protocol's
//! spec: a change that breaks one of them breaks every client (the desktop
//! webview, the HTTP SSE stream, third-party UIs), so shapes only change here
//! deliberately.

use harness_protocol::{
    ApprovalAnswer, ApprovalKind, Choice, FleetActivityKind, FleetAgentPhase, FleetSource,
    LocalPhase, PreviewPhase, ProtocolEvent, Question, QuestionAnswer, SessionInfo, ToolPhase,
    TurnRequest,
};

fn json(event: &ProtocolEvent) -> serde_json::Value {
    serde_json::to_value(event).expect("event serializes")
}

/// Serialize → deserialize must return the identical event, for every variant
/// a client can receive. (The SSE stream and any recorded event log depend on
/// this round-trip.)
fn round_trips(event: ProtocolEvent) {
    let value = json(&event);
    let back: ProtocolEvent = serde_json::from_value(value).expect("event deserializes");
    assert_eq!(back, event);
}

#[test]
fn token_event_wire_shape() {
    let event = ProtocolEvent::Token {
        session: "s1".into(),
        token: "hello".into(),
    };
    assert_eq!(
        json(&event),
        serde_json::json!({"type": "agent.token", "session": "s1", "token": "hello"})
    );
    round_trips(event);
}

#[test]
fn tool_event_wire_shape() {
    let event = ProtocolEvent::Tool {
        failed: false,
        session: "s1".into(),
        call_id: "call_1".into(),
        phase: ToolPhase::Start,
        name: "run_shell".into(),
        detail: "{\"command\":\"ls\"}".into(),
    };
    let value = json(&event);
    assert_eq!(value["type"], "agent.tool");
    assert_eq!(value["phase"], "start");
    round_trips(event);

    let end = ProtocolEvent::Tool {
        failed: false,
        session: "s1".into(),
        call_id: "call_1".into(),
        phase: ToolPhase::End,
        name: "run_shell".into(),
        detail: "ok".into(),
    };
    assert_eq!(json(&end)["phase"], "end");
}

#[test]
fn tool_delta_and_usage_wire_shapes() {
    let delta = ProtocolEvent::ToolDelta {
        session: "s1".into(),
        name: "canvas".into(),
        delta: "chunk".into(),
    };
    assert_eq!(json(&delta)["type"], "agent.tool_delta");
    round_trips(delta);

    let usage = ProtocolEvent::Usage {
        session: "s1".into(),
        tokens_used: 105,
        context_tokens: 90,
        context_window: 8192,
        prompt_tokens_used: 100,
        completion_tokens_used: 5,
    };
    let value = json(&usage);
    assert_eq!(value["type"], "agent.usage");
    assert_eq!(value["tokens_used"], 105);
    assert_eq!(value["context_window"], 8192);
    round_trips(usage);
}

#[test]
fn throughput_wire_shape() {
    let reading = ProtocolEvent::Throughput {
        session: "s1".into(),
        model: "gemma-4-26b-a4b-q3".into(),
        output_tokens: 446,
        tokens_per_sec: Some(44.6),
        overall: false,
        decode_ms: 10_000,
        ttft_ms: 820,
        exact: true,
        done: true,
    };
    let value = json(&reading);
    assert_eq!(value["type"], "agent.throughput");
    assert_eq!(value["tokens_per_sec"], 44.6);
    assert_eq!(value["overall"], false);
    assert_eq!(value["ttft_ms"], 820);
    assert_eq!(reading.channel(), "agent://throughput");
    assert_eq!(reading.session(), Some("s1"));
    round_trips(reading);
}

#[test]
fn turn_lifecycle_wire_shapes() {
    let started = ProtocolEvent::TurnStarted {
        session: "s1".into(),
    };
    assert_eq!(
        json(&started),
        serde_json::json!({"type": "turn.started", "session": "s1"})
    );
    round_trips(started);

    let completed = ProtocolEvent::TurnCompleted {
        session: "s1".into(),
        text: "done".into(),
    };
    assert_eq!(json(&completed)["type"], "turn.completed");
    round_trips(completed);

    let failed = ProtocolEvent::TurnFailed {
        session: "s1".into(),
        error: "401 unauthorized".into(),
    };
    assert_eq!(json(&failed)["type"], "turn.failed");
    round_trips(failed);

    let interjected = ProtocolEvent::Interjected {
        session: "s1".into(),
        text: "also check the tests".into(),
    };
    assert_eq!(
        json(&interjected),
        serde_json::json!({
            "type": "turn.interjected",
            "session": "s1",
            "text": "also check the tests",
        })
    );
    round_trips(interjected);

    let ready = ProtocolEvent::DeliveryReady {
        session: "s1".into(),
    };
    assert_eq!(
        json(&ready),
        serde_json::json!({"type": "turn.delivery_ready", "session": "s1"})
    );
    round_trips(ready);
}

#[test]
fn stage_and_plan_wire_shapes() {
    let stage = ProtocolEvent::StageChanged {
        session: "s1".into(),
        combo: "frugal".into(),
        stage: "implement".into(),
        model: "small".into(),
        reason: "plan approved".into(),
    };
    assert_eq!(
        json(&stage),
        serde_json::json!({
            "type": "session.stage",
            "session": "s1",
            "combo": "frugal",
            "stage": "implement",
            "model": "small",
            "reason": "plan approved",
        })
    );
    assert_eq!(stage.channel(), "session://stage");
    assert_eq!(stage.session(), Some("s1"));
    round_trips(stage);

    let plan_mode = ProtocolEvent::PlanMode {
        session: "s1".into(),
        on: true,
    };
    assert_eq!(
        json(&plan_mode),
        serde_json::json!({"type": "session.plan_mode", "session": "s1", "on": true})
    );
    assert_eq!(plan_mode.channel(), "session://plan-mode");
    round_trips(plan_mode);

    let ready = ProtocolEvent::PlanReady {
        session: "s1".into(),
        path: ".oxen-harness/plans/add-cache.md".into(),
        text: "## Approach".into(),
    };
    assert_eq!(json(&ready)["type"], "plan.ready");
    assert_eq!(ready.channel(), "plan://ready");
    round_trips(ready);
}

#[test]
fn question_event_carries_session_and_claude_code_shape() {
    let event = ProtocolEvent::Question {
        session: "s1".into(),
        id: "q0".into(),
        questions: vec![Question {
            question: "Which DB?".into(),
            header: "Storage".into(),
            options: vec![Choice {
                label: "SQLite".into(),
                description: "file-backed".into(),
            }],
            multi_select: true,
        }],
    };
    let value = json(&event);
    assert_eq!(value["type"], "agent.question");
    assert_eq!(value["session"], "s1");
    // The camelCase rename matches harness-tools' model-facing schema.
    assert_eq!(value["questions"][0]["multiSelect"], true);
    round_trips(event);
}

/// `harness_tools::Question` and the protocol's `Question` must stay
/// serde-compatible: the host converts by construction, but a recorded JSON
/// payload from either side must parse as the other.
#[test]
fn question_matches_harness_tools_shape() {
    let tools_question = harness_tools::Question {
        question: "Which DB?".into(),
        header: "Storage".into(),
        options: vec![harness_tools::Choice {
            label: "SQLite".into(),
            description: "file-backed".into(),
        }],
        multi_select: true,
    };
    let value = serde_json::to_value(&tools_question).unwrap();
    let protocol: Question = serde_json::from_value(value.clone()).expect("shapes match");
    assert_eq!(serde_json::to_value(&protocol).unwrap(), value);

    let answer = QuestionAnswer {
        header: "Storage".into(),
        question: "Which DB?".into(),
        selected: vec!["SQLite".into()],
    };
    let tools_answer: harness_tools::QuestionAnswer =
        serde_json::from_value(serde_json::to_value(&answer).unwrap()).expect("shapes match");
    assert_eq!(tools_answer.selected, vec!["SQLite".to_string()]);
}

#[test]
fn approval_request_wire_shape() {
    let event = ProtocolEvent::ApprovalRequest {
        call_id: None,
        session: "s1".into(),
        id: "a0".into(),
        kind: ApprovalKind::Shell,
        tool: "run_shell".into(),
        command: "rm -rf build".into(),
        risk: "destructive".into(),
        reasons: vec!["deletes files".into()],
        grant_label: "commands starting with `rm`".into(),
        offer_project_grant: true,
        offer_trash: true,
    };
    let value = json(&event);
    assert_eq!(value["type"], "agent.approval_request");
    assert_eq!(value["kind"], "shell");
    assert_eq!(value["offer_trash"], true);
    round_trips(event);

    // The other gate kinds keep their snake_case labels.
    assert_eq!(
        serde_json::to_value(ApprovalKind::FileEdit).unwrap(),
        "file_edit"
    );
    assert_eq!(
        serde_json::to_value(ApprovalKind::GitCommit).unwrap(),
        "git_commit"
    );
    assert_eq!(serde_json::to_value(ApprovalKind::Ship).unwrap(), "ship");
}

#[test]
fn approval_answer_decision_keywords() {
    // The decision keywords the desktop already sends; the HTTP server reuses
    // them verbatim so one client vocabulary drives both hosts.
    let answer: ApprovalAnswer =
        serde_json::from_value(serde_json::json!({"decision": "once"})).unwrap();
    assert_eq!(answer.decision, "once");
    assert_eq!(answer.message, None);

    let deny: ApprovalAnswer =
        serde_json::from_value(serde_json::json!({"decision": "deny", "message": "not on main"}))
            .unwrap();
    assert_eq!(deny.message.as_deref(), Some("not on main"));
}

#[test]
fn fleet_event_wire_shapes() {
    let started = ProtocolEvent::FleetStarted {
        session: "s1".into(),
        fleet: "fleet-7".into(),
        agents: vec!["lane a".into(), "lane b".into()],
        source: FleetSource::Turn,
        call: Some("call_9".into()),
    };
    let value = json(&started);
    assert_eq!(value["type"], "fleet.started");
    assert_eq!(value["call"], "call_9");
    assert_eq!(value["source"], "turn");
    assert_eq!(value["fleet"], "fleet-7");
    round_trips(started);

    let agent = ProtocolEvent::FleetAgent {
        session: "s1".into(),
        fleet: "fleet-7".into(),
        agent: 1,
        lane: "lane-b".into(),
        name: "lane b".into(),
        phase: FleetAgentPhase::Done,
        tokens: 1200,
        summary: "finished".into(),
    };
    assert_eq!(json(&agent)["phase"], "done");
    round_trips(agent);

    let activity = ProtocolEvent::FleetActivity {
        session: "s1".into(),
        fleet: "fleet-7".into(),
        agent: 0,
        kind: FleetActivityKind::Token,
        text: "thinking".into(),
        tokens: None,
    };
    assert_eq!(json(&activity)["kind"], "token");
    round_trips(activity);

    round_trips(ProtocolEvent::FleetCompleted {
        session: "s1".into(),
        fleet: "fleet-7".into(),
    });
    let tasks = ProtocolEvent::TasksChanged {
        session: "s1".into(),
        tasks: vec![harness_protocol::TaskSummary {
            id: 3,
            command: "npm run dev".into(),
            running: true,
            exit_code: None,
            killed: false,
            elapsed_secs: 42,
            last_line: "ready on :5173".into(),
        }],
    };
    assert_eq!(json(&tasks)["type"], "tasks.changed");
    round_trips(tasks);

    let media = ProtocolEvent::MediaChanged {
        session: "s1".into(),
        root: "/w/project".into(),
        items: vec![harness_protocol::MediaItem {
            id: "dc9f746b".into(),
            session: "s1".into(),
            turn_seq: Some(12),
            call_id: Some("call_7".into()),
            batch: "b1".into(),
            index: 1,
            kind: "video".into(),
            model: "bytedance-seedance-2-0-fast-text-to-video".into(),
            prompt: "an ox at dawn".into(),
            params: serde_json::json!({"duration": 5, "resolution": "720p"}),
            refs: vec!["generations/refs/3f9a.png".into()],
            path: Some("generations/2026-09-13/1402-an-ox-at-dawn-1.mp4".into()),
            poster: Some("generations/2026-09-13/1402-an-ox-at-dawn-1.jpg".into()),
            bytes: 8_123_456,
            width: None,
            height: None,
            duration_secs: Some(5.0),
            cost_usd: Some(0.865),
            status: "succeeded".into(),
            error: None,
            created_at: 1_789_000_000,
            completed_at: Some(1_789_000_184),
            parent: None,
            seed: Some(serde_json::json!(42)),
            sources: vec![harness_protocol::MediaSource {
                path: "generations/refs/3f9a.png".into(),
                origin: "attachment".into(),
                label: Some("[Image #1]".into()),
                source: "/Users/me/photo.png".into(),
                generation: None,
                kind: "image".into(),
                sha256: "3f9a".into(),
            }],
            agent_prompt: Some("an ox at dawn like [Image #1]".into()),
            provider: Some(serde_json::json!({"status": "succeeded"})),
            progress: Some(harness_protocol::MediaProgress {
                phase: "sampling".into(),
                step: Some(2),
                total: Some(4),
                note: Some("memory is tight".into()),
            }),
        }],
        uploads: vec![harness_protocol::MediaUpload {
            id: "u1".into(),
            session: "s1".into(),
            label: Some("[Image #1]".into()),
            filename: "photo.png".into(),
            kind: "image".into(),
            bytes_sent: 512,
            bytes_total: 2048,
            status: "uploading".into(),
            error: None,
            started_at: 1_789_000_000,
        }],
    };
    assert_eq!(json(&media)["type"], "media.changed");
    assert_eq!(json(&media)["uploads"][0]["status"], "uploading");
    assert_eq!(json(&media)["items"][0]["status"], "succeeded");
    round_trips(media);

    let budget = ProtocolEvent::FleetBudget {
        session: "s1".into(),
        fleet: "fleet-7".into(),
        tokens: 42_000,
        max_tokens: 1_500_000,
        requests: 7,
        max_requests: 200,
        spawns: 3,
        max_spawns: 24,
    };
    assert_eq!(json(&budget)["type"], "fleet.budget");
    round_trips(budget);
}

#[test]
fn retry_without_the_detail_fields_still_parses() {
    // An older server omits model/endpoint/status/detail; a newer client must
    // read its retry events rather than dropping them.
    let json = r#"{"type":"agent.retry","session":"s1","attempt":1,"max_attempts":4,"delay_ms":1000,"error":"Oxen API error (502): boom"}"#;
    let event: ProtocolEvent = serde_json::from_str(json).unwrap();
    match event {
        ProtocolEvent::Retry {
            model,
            endpoint,
            status,
            detail,
            ..
        } => {
            assert_eq!(model, "");
            assert_eq!(endpoint, "");
            assert_eq!(status, None);
            assert_eq!(detail, None);
        }
        other => panic!("expected a retry, got {other:?}"),
    }
}

#[test]
fn remaining_variants_round_trip() {
    for event in [
        ProtocolEvent::Compacted {
            session: "s1".into(),
            detail: "trimmed 12 messages".into(),
            total: 2,
        },
        ProtocolEvent::Retry {
            session: "s1".into(),
            attempt: 1,
            max_attempts: 3,
            delay_ms: 500,
            error: "connection reset".into(),
            switching_to: None,
            model: "claude-opus-4-8".into(),
            endpoint: "https://hub.oxen.ai/api/ai".into(),
            status: None,
            detail: Some("error sending request\n  caused by: connection reset".into()),
        },
        ProtocolEvent::Retry {
            session: "s1".into(),
            attempt: 3,
            max_attempts: 3,
            delay_ms: 0,
            error: "provider error".into(),
            switching_to: Some("backup-model".into()),
            model: "claude-opus-4-8".into(),
            endpoint: "https://hub.oxen.ai/api/ai".into(),
            status: Some(502),
            detail: Some(r#"{"error":{"title":"provider error"}}"#.into()),
        },
        ProtocolEvent::Compression {
            session: "s1".into(),
            mode: "on".into(),
            saved_tokens: 100,
            total_saved_tokens: 400,
            results_compressed: 2,
        },
        ProtocolEvent::Approval {
            session: "s1".into(),
            phase: harness_protocol::ApprovalPhase::Resolved,
            name: "run_shell".into(),
            command: "ls".into(),
            decision: "allow once".into(),
        },
        ProtocolEvent::Canvas {
            session: "s1".into(),
            id: "c1".into(),
            title: "Doc".into(),
            format: "markdown".into(),
            language: None,
            content: "# hi".into(),
            path: None,
        },
        ProtocolEvent::CanvasWriting {
            session: "s1".into(),
        },
        ProtocolEvent::OpenFile {
            session: "s1".into(),
            paths: vec!["src/main.rs".into()],
        },
        ProtocolEvent::ReviewProgress {
            session: "s1".into(),
            step: "find".into(),
            index: 0,
            total: 3,
            agents: vec!["bugs".into()],
            stage: Some("review".into()),
            model: Some("finder".into()),
        },
        ProtocolEvent::ReviewToken {
            session: "s1".into(),
            token: "looking".into(),
        },
        ProtocolEvent::ReviewTool {
            session: "s1".into(),
            name: "read_file".into(),
        },
        ProtocolEvent::PreviewStatus {
            session: "s1".into(),
            phase: PreviewPhase::Ready,
            name: "dev".into(),
            command: "npm run dev".into(),
            url: Some("http://localhost:5173".into()),
            port: Some(5173),
            message: None,
        },
        ProtocolEvent::PreviewConsole {
            session: "s1".into(),
            text: "TypeError: x is undefined".into(),
        },
        ProtocolEvent::LocalStatus {
            model: "qwen".into(),
            phase: LocalPhase::Loading,
        },
        ProtocolEvent::DownloadProgress {
            id: "qwen".into(),
            downloaded: 10,
            total: Some(100),
            fraction: Some(0.1),
        },
        ProtocolEvent::MemoryNotice {
            level: "stopped".into(),
            model: "Iris-3B Turbo".into(),
            message: "Stopped Iris-3B Turbo to protect your computer.".into(),
            at: 1_789_000_000,
            hogs: vec![harness_protocol::MemoryHog {
                name: "Docker".into(),
                bytes: 4 << 30,
                bundle: true,
            }],
        },
        ProtocolEvent::LocalMediaProgress {
            id: "local/iris-3b-turbo".into(),
            phase: "weights".into(),
            file: Some("turbo/model.safetensors".into()),
            done_bytes: 10,
            total_bytes: 100,
            error: None,
        },
    ] {
        round_trips(event);
    }
}

/// The memory meter's payload: system memory, this host's model servers,
/// and the last notice.
#[test]
fn memory_status_round_trips() {
    let status = harness_protocol::MemoryStatus {
        system: Some(harness_protocol::MemorySystem {
            total_bytes: 38_654_705_664,
            used_bytes: 30_000_000_000,
            available_bytes: 8_654_705_664,
            compressed_bytes: 5_000_000_000,
            swap_used_bytes: 20_000_000_000,
            free_percent: 47,
            pressure: "warn".into(),
        }),
        processes: vec![harness_protocol::LocalModelProcess {
            kind: "chat".into(),
            model: "gemma-4-26b-a4b-q3".into(),
            pid: 4242,
            footprint_bytes: 13_000_000_000,
        }],
        notice: None,
    };
    let back: harness_protocol::MemoryStatus =
        serde_json::from_value(serde_json::to_value(&status).expect("serializes"))
            .expect("round trip");
    assert_eq!(back, status);
}

/// Every event maps onto the channel name the desktop webview already listens
/// on (`app/src/lib/agentEvents.ts`), so the Tauri adapter can emit protocol
/// events without the frontend changing.
#[test]
fn legacy_channel_names() {
    let cases: Vec<(ProtocolEvent, &str)> = vec![
        (
            ProtocolEvent::Token {
                session: "s".into(),
                token: "t".into(),
            },
            "agent://token",
        ),
        (
            ProtocolEvent::Tool {
                failed: false,
                session: "s".into(),
                call_id: "c".into(),
                phase: ToolPhase::Start,
                name: "n".into(),
                detail: "d".into(),
            },
            "agent://tool",
        ),
        (
            ProtocolEvent::ToolDelta {
                session: "s".into(),
                name: "n".into(),
                delta: "d".into(),
            },
            "agent://tool-delta",
        ),
        (
            ProtocolEvent::Usage {
                session: "s".into(),
                tokens_used: 0,
                context_tokens: 0,
                context_window: 0,
                prompt_tokens_used: 0,
                completion_tokens_used: 0,
            },
            "agent://usage",
        ),
        (
            ProtocolEvent::MemoriesUsed {
                session: "s".into(),
                revisions: vec!["rev".into()],
            },
            "agent://memories-used",
        ),
        (
            ProtocolEvent::Compacted {
                session: "s".into(),
                detail: "d".into(),
                total: 1,
            },
            "agent://compacted",
        ),
        (
            ProtocolEvent::Retry {
                session: "s".into(),
                attempt: 0,
                max_attempts: 0,
                delay_ms: 0,
                error: "e".into(),
                switching_to: None,
                model: String::new(),
                endpoint: String::new(),
                status: None,
                detail: None,
            },
            "agent://retry",
        ),
        (
            ProtocolEvent::Compression {
                session: "s".into(),
                mode: "on".into(),
                saved_tokens: 0,
                total_saved_tokens: 0,
                results_compressed: 0,
            },
            "agent://compression",
        ),
        (
            ProtocolEvent::Question {
                session: "s".into(),
                id: "q".into(),
                questions: vec![],
            },
            "agent://question",
        ),
        (
            ProtocolEvent::Canvas {
                session: "s".into(),
                id: "c".into(),
                title: "t".into(),
                format: "markdown".into(),
                language: None,
                content: "".into(),
                path: None,
            },
            "agent://canvas",
        ),
        (
            ProtocolEvent::CanvasWriting {
                session: "s".into(),
            },
            "agent://canvas-writing",
        ),
        (
            ProtocolEvent::OpenFile {
                session: "s".into(),
                paths: vec![],
            },
            "agent://open-file",
        ),
        (
            ProtocolEvent::ApprovalRequest {
                call_id: None,
                session: "s".into(),
                id: "a".into(),
                kind: ApprovalKind::Shell,
                tool: "t".into(),
                command: "c".into(),
                risk: "r".into(),
                reasons: vec![],
                grant_label: "g".into(),
                offer_project_grant: false,
                offer_trash: false,
            },
            "agent://approval-request",
        ),
        (
            ProtocolEvent::Approval {
                session: "s".into(),
                phase: harness_protocol::ApprovalPhase::Pending,
                name: "n".into(),
                command: "c".into(),
                decision: "".into(),
            },
            "agent://approval",
        ),
        (
            ProtocolEvent::TurnStarted {
                session: "s".into(),
            },
            "turn://started",
        ),
        (
            ProtocolEvent::TurnCompleted {
                session: "s".into(),
                text: "t".into(),
            },
            "turn://completed",
        ),
        (
            ProtocolEvent::TurnFailed {
                session: "s".into(),
                error: "e".into(),
            },
            "turn://failed",
        ),
        (
            ProtocolEvent::Interjected {
                session: "s".into(),
                text: "t".into(),
            },
            "turn://interjected",
        ),
        (
            ProtocolEvent::DeliveryReady {
                session: "s".into(),
            },
            "turn://delivery-ready",
        ),
        (
            ProtocolEvent::FleetStarted {
                session: "s".into(),
                fleet: "f".into(),
                agents: vec![],
                source: FleetSource::Review,
                call: None,
            },
            "fleet://started",
        ),
        (
            ProtocolEvent::FleetAgent {
                session: "s".into(),
                fleet: "f".into(),
                agent: 0,
                lane: "l".into(),
                name: "n".into(),
                phase: FleetAgentPhase::Started,
                tokens: 0,
                summary: "".into(),
            },
            "fleet://agent",
        ),
        (
            ProtocolEvent::FleetActivity {
                session: "s".into(),
                fleet: "f".into(),
                agent: 0,
                kind: FleetActivityKind::Tool,
                text: "".into(),
                tokens: None,
            },
            "fleet://agent-activity",
        ),
        (
            ProtocolEvent::FleetCompleted {
                session: "s".into(),
                fleet: "f".into(),
            },
            "fleet://completed",
        ),
        (
            ProtocolEvent::FleetBudget {
                session: "s".into(),
                fleet: "f".into(),
                tokens: 0,
                max_tokens: 1,
                requests: 0,
                max_requests: 1,
                spawns: 0,
                max_spawns: 1,
            },
            "fleet://budget",
        ),
        (
            ProtocolEvent::TasksChanged {
                session: "s".into(),
                tasks: vec![],
            },
            "tasks://changed",
        ),
        (
            ProtocolEvent::MediaChanged {
                session: "s".into(),
                root: "/w".into(),
                items: vec![],
                uploads: vec![],
            },
            "media://changed",
        ),
        (
            ProtocolEvent::ReviewProgress {
                session: "s".into(),
                step: "s".into(),
                index: 0,
                total: 0,
                agents: vec![],
                stage: None,
                model: None,
            },
            "review://progress",
        ),
        (
            ProtocolEvent::ReviewToken {
                session: "s".into(),
                token: "t".into(),
            },
            "review://token",
        ),
        (
            ProtocolEvent::ReviewTool {
                session: "s".into(),
                name: "n".into(),
            },
            "review://tool",
        ),
        (
            ProtocolEvent::PreviewStatus {
                session: "s".into(),
                phase: PreviewPhase::Starting,
                name: "n".into(),
                command: "c".into(),
                url: None,
                port: None,
                message: None,
            },
            "preview://status",
        ),
        (
            ProtocolEvent::PreviewConsole {
                session: "s".into(),
                text: "t".into(),
            },
            "preview://console",
        ),
        (
            ProtocolEvent::LocalStatus {
                model: "m".into(),
                phase: LocalPhase::Ready,
            },
            "local://status",
        ),
        (
            ProtocolEvent::DownloadProgress {
                id: "m".into(),
                downloaded: 0,
                total: None,
                fraction: None,
            },
            "models://progress",
        ),
        (
            ProtocolEvent::MemoryNotice {
                level: "warn".into(),
                model: "m".into(),
                message: String::new(),
                at: 0,
                hogs: Vec::new(),
            },
            "memory://notice",
        ),
        (
            ProtocolEvent::LocalMediaProgress {
                id: "m".into(),
                phase: "done".into(),
                file: None,
                done_bytes: 0,
                total_bytes: 0,
                error: None,
            },
            "local-media://progress",
        ),
    ];
    for (event, channel) in cases {
        assert_eq!(event.channel(), channel, "channel for {event:?}");
    }
}

/// `session()` exposes the routing key for every session-scoped event, and
/// `None` for the app-wide ones (local model status, download progress).
#[test]
fn session_accessor() {
    let scoped = ProtocolEvent::Token {
        session: "s9".into(),
        token: "t".into(),
    };
    assert_eq!(scoped.session(), Some("s9"));

    let global = ProtocolEvent::LocalStatus {
        model: "m".into(),
        phase: LocalPhase::Starting,
    };
    assert_eq!(global.session(), None);
}

#[test]
fn dto_wire_shapes() {
    let info = SessionInfo {
        model: "claude-opus-4-8".into(),
        workspace: "/tmp/proj".into(),
        session_id: "s1".into(),
        tokens_used: 100,
        context_tokens: 50,
        context_window: 200_000,
        compression_mode: "off".into(),
        permission_mode: "relaxed".into(),
        service_tier: Some("ultrafast".into()),
        service_tiers: vec!["ultrafast".into()],
        combo: None,
        plan_mode: false,
    };
    let value = serde_json::to_value(&info).unwrap();
    assert_eq!(value["session_id"], "s1");
    // A single-model chat's info reads as it did before combos existed.
    assert!(value.get("combo").is_none());
    let back: SessionInfo = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(back, info);
    // And an older server's info (no plan_mode, no combo) still parses.
    let mut older = value;
    older.as_object_mut().unwrap().remove("plan_mode");
    assert_eq!(serde_json::from_value::<SessionInfo>(older).unwrap(), info);

    let staged = SessionInfo {
        plan_mode: true,
        combo: Some(harness_protocol::ComboInfo {
            name: "frugal".into(),
            stage: "plan".into(),
            auto: false,
            saved: true,
            seats: vec![
                harness_protocol::ComboSeat {
                    stage: "plan".into(),
                    model: "big".into(),
                    effort: Some("high".into()),
                    tier: None,
                    own: true,
                },
                harness_protocol::ComboSeat {
                    stage: "implement".into(),
                    model: "small".into(),
                    effort: None,
                    tier: None,
                    own: false,
                },
            ],
        }),
        ..info.clone()
    };
    let value = serde_json::to_value(&staged).unwrap();
    assert_eq!(value["combo"]["stage"], "plan");
    assert_eq!(
        value["combo"]["seats"][1],
        serde_json::json!({"stage": "implement", "model": "small", "own": false})
    );
    assert_eq!(
        serde_json::from_value::<SessionInfo>(value).unwrap(),
        staged
    );

    let request: TurnRequest = serde_json::from_value(serde_json::json!({
        "prompt": "hello",
    }))
    .unwrap();
    assert_eq!(request.prompt, "hello");
    assert!(request.attachments.is_empty());
}

#[test]
fn review_result_wire_shape() {
    let review: harness_protocol::ReviewResult = serde_json::from_value(serde_json::json!({
        "status": "ok",
        "user": "review my diff",
        "assistant": "Found 2 issues…",
        "findings": 2,
        "tokens_used": 1200,
    }))
    .unwrap();
    assert_eq!(review.status, "ok");
    assert_eq!(review.findings, 2);
}

#[test]
fn thread_wire_shapes() {
    // An entry from before the finished/seen marks still parses (both default to 0).
    let entry: harness_protocol::ThreadEntry = serde_json::from_value(serde_json::json!({
        "id": "s1",
        "workspace": "/tmp/proj",
        "model": "claude-opus-4-8",
        "created_at": 1_753_000_000,
        "last_activity_at": 1_753_000_500,
        "title": "fix flaky sse test",
        "message_count": 12,
        "mid_turn": false,
    }))
    .unwrap();
    assert_eq!(entry.finished_at, 0);
    assert_eq!(entry.seen_at, 0);

    let snapshot = harness_protocol::ThreadSnapshot {
        entries: vec![entry],
        running: vec!["s2".into()],
    };
    let value = serde_json::to_value(&snapshot).unwrap();
    let back: harness_protocol::ThreadSnapshot = serde_json::from_value(value).unwrap();
    assert_eq!(back, snapshot);
}

/// The protocol self-describes: JSON Schema generation must work for the event
/// enum and DTOs (this is what the TS type generation consumes).
#[test]
fn json_schema_generates() {
    let schema = schemars::schema_for!(ProtocolEvent);
    let text = serde_json::to_string(&schema).unwrap();
    assert!(text.contains("agent.token"));
    assert!(schemars::schema_for!(SessionInfo).as_value().is_object());
}

/// `kind()` spells every wire tag a second time, by hand. Build the smallest
/// valid instance of each variant from the JSON Schema — so a new variant is
/// covered without anyone listing it here — and check that `kind()` names the
/// same tag serde writes.
#[test]
fn kind_matches_the_serialized_tag_for_every_variant() {
    use serde_json::Value;

    fn minimal(schema: &Value, defs: &Value) -> Value {
        if let Some(name) = schema["$ref"].as_str() {
            let name = name.trim_start_matches("#/$defs/");
            return minimal(&defs[name], defs);
        }
        if let Some(value) = schema.get("const") {
            return value.clone();
        }
        if let Some(first) = schema["enum"].as_array().and_then(|e| e.first()) {
            return first.clone();
        }
        for key in ["oneOf", "anyOf"] {
            if let Some(first) = schema[key].as_array().and_then(|b| b.first()) {
                return minimal(first, defs);
            }
        }
        let ty = match &schema["type"] {
            Value::Array(types) => types.first().and_then(Value::as_str),
            other => other.as_str(),
        };
        match ty {
            Some("object") => {
                let mut object = serde_json::Map::new();
                for field in schema["required"].as_array().into_iter().flatten() {
                    let field = field.as_str().expect("required names are strings");
                    object.insert(field.into(), minimal(&schema["properties"][field], defs));
                }
                Value::Object(object)
            }
            Some("array") => Value::Array(Vec::new()),
            Some("string") => Value::String(String::new()),
            Some("integer") | Some("number") => Value::from(0),
            Some("boolean") => Value::Bool(false),
            _ => Value::Null,
        }
    }

    let schema = schemars::schema_for!(ProtocolEvent).to_value();
    let variants = schema["oneOf"]
        .as_array()
        .expect("a tagged enum is a oneOf");
    assert!(
        variants.len() > 30,
        "found only {} variants",
        variants.len()
    );
    for variant in variants {
        let tag = variant["properties"]["type"]["const"]
            .as_str()
            .expect("each variant pins its tag");
        let instance = minimal(variant, &schema["$defs"]);
        let event: ProtocolEvent = serde_json::from_value(instance)
            .unwrap_or_else(|e| panic!("minimal `{tag}` must deserialize: {e}"));
        assert_eq!(event.kind(), tag, "kind() disagrees with the serde tag");
        assert_eq!(json(&event)["type"], tag);
    }
}
