//! A chat on a combo: each stage runs on its own model, the plan check
//! decides when to plan, an approved plan hands over to the implementing
//! model, and an auto combo runs plan → implement → review → fix by itself,
//! with every call ledgered under its stage.
//!
//! Its own test binary: combos and the remembered default live in a config
//! home no other test shares, and the scenarios run as one sequence because
//! that home is process-wide.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use harness_host::combo::ComboChoice;
use harness_host::{EventSink, SessionService};
use harness_llm::OxenClient;
use harness_protocol::ProtocolEvent;
use harness_runtime::combos::{parse_inline, Scope};
use harness_store::{HistoryStore, UsageFilter, UsageGroup};

#[derive(Default)]
struct Events(Mutex<Vec<ProtocolEvent>>);

impl EventSink for Events {
    fn emit(&self, event: ProtocolEvent) {
        self.0.lock().unwrap().push(event);
    }
}

impl Events {
    /// The wire tags emitted since the last call, in order, leaving out the
    /// per-token chatter.
    fn drain(&self) -> Vec<ProtocolEvent> {
        std::mem::take(&mut *self.0.lock().unwrap())
            .into_iter()
            .filter(|e| {
                matches!(
                    e,
                    ProtocolEvent::StageChanged { .. }
                        | ProtocolEvent::PlanMode { .. }
                        | ProtocolEvent::PlanReady { .. }
                        | ProtocolEvent::Notice { .. }
                        | ProtocolEvent::ReviewProgress { .. }
                )
            })
            .collect()
    }
}

fn stages(events: &[ProtocolEvent]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|e| match e {
            ProtocolEvent::StageChanged { stage, model, .. } => {
                Some((stage.clone(), model.clone()))
            }
            _ => None,
        })
        .collect()
}

fn notices(events: &[ProtocolEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            ProtocolEvent::Notice { kind, .. } => Some(kind.clone()),
            _ => None,
        })
        .collect()
}

fn sse(text: &str) -> String {
    format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        serde_json::json!({
            "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": "stop"}]
        }),
        serde_json::json!({
            "choices": [],
            "usage": {"prompt_tokens": 1000, "completion_tokens": 100, "total_tokens": 1100}
        }),
    )
}

/// A reply from `model` to any request whose body contains `marker`.
fn reply(server: &mut mockito::Server, model: &str, marker: &str, text: &str) -> mockito::Mock {
    server
        .mock("POST", "/chat/completions")
        .match_body(mockito::Matcher::AllOf(vec![
            mockito::Matcher::Regex(format!(r#""model":"{model}""#)),
            mockito::Matcher::Regex(marker.to_string()),
        ]))
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(sse(text))
}

fn launch(
    url: &str,
    store: Arc<HistoryStore>,
    workspace: &Path,
    events: Arc<Events>,
) -> SessionService {
    let url = url.to_string();
    SessionService::builder(events)
        .store(store)
        .cloud_model("base-model")
        .active_project(workspace)
        .client_factory(move |model| Ok(OxenClient::new(url.clone(), "sk-test", model)))
        .build()
}

/// The models and stages a chat's calls were ledgered under, oldest first.
fn ledger(store: &HistoryStore, session: &str) -> Vec<(String, String, String)> {
    store
        .usage_calls(&UsageFilter {
            tree: Some(session),
            ..Default::default()
        })
        .unwrap()
        .into_iter()
        .map(|c| (c.stage, c.kind, c.model))
        .collect()
}

fn row(stage: &str, kind: &str, model: &str) -> (String, String, String) {
    (stage.into(), kind.into(), model.into())
}

/// The planner's two replies for a prompt containing `marker`: a
/// `write_file` call that saves `body` as the plan `name`, then (once the
/// tool result is in the request) the words that end the turn. The plan is
/// tied to the turn by this tool call, as it is in a real run.
async fn planner_writes(
    server: &mut mockito::Server,
    marker: &str,
    name: &str,
    body: &str,
) -> (mockito::Mock, mockito::Mock) {
    let args = serde_json::json!({
        "path": format!(".oxen-harness/plans/{name}"),
        "content": format!("## Approach\n{body}"),
    })
    .to_string();
    let call = format!(
        "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        serde_json::json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
            "index": 0, "id": "call_plan", "type": "function",
            "function": {"name": "write_file", "arguments": args},
        }]}}]}),
        serde_json::json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
        serde_json::json!({
            "choices": [],
            "usage": {"prompt_tokens": 1000, "completion_tokens": 100, "total_tokens": 1100}
        }),
    );
    // Created first, so it wins once the request carries the tool's result.
    let done = server
        .mock("POST", "/chat/completions")
        .match_body(mockito::Matcher::AllOf(vec![
            mockito::Matcher::Regex(r#""model":"planner""#.into()),
            mockito::Matcher::Regex(marker.to_string()),
            mockito::Matcher::Regex(r#""role":"tool""#.into()),
        ]))
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(sse("the plan is ready"))
        .expect(1)
        .create_async()
        .await;
    let write = server
        .mock("POST", "/chat/completions")
        .match_body(mockito::Matcher::AllOf(vec![
            mockito::Matcher::Regex(r#""model":"planner""#.into()),
            mockito::Matcher::Regex(marker.to_string()),
        ]))
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body(call)
        .expect(1)
        .create_async()
        .await;
    (write, done)
}

fn git(root: &Path, args: &[&str]) -> bool {
    std::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .output()
        .is_ok_and(|out| out.status.success())
}

#[tokio::test]
async fn a_chat_on_a_combo_runs_each_stage_on_its_own_model() {
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("OXEN_HARNESS_DIR", home.path());
    let mut server = mockito::Server::new_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let store = Arc::new(HistoryStore::open_in_memory().unwrap());
    let events = Arc::new(Events::default());
    let service = launch(
        &server.url(),
        store.clone(),
        workspace.path(),
        events.clone(),
    );
    let chat = service.new_session().await.unwrap();
    assert_eq!(chat.model, "base-model");
    assert_eq!(chat.combo, None);
    let chat = chat.session_id;

    let frugal = parse_inline(
        "frugal",
        "plan=planner,implement=coder,review=finder,verify=checker,smol=tiny,smart",
    )
    .unwrap();
    let listed = service.save_combo(&chat, Scope::User, &frugal).unwrap();
    assert_eq!(listed.len(), 1);

    // --- Picking a combo moves the chat to its implementing model. ---------
    let info = service
        .set_session_combo(&chat, ComboChoice::Saved("Frugal".into()))
        .await
        .unwrap();
    assert_eq!(info.model, "coder");
    let combo = info.combo.expect("the chat reports its combo");
    assert_eq!(
        (combo.name.as_str(), combo.stage.as_str()),
        ("frugal", "implement")
    );
    let fix = combo.seats.iter().find(|s| s.stage == "fix").unwrap();
    assert_eq!((fix.model.as_str(), fix.own), ("coder", false));
    assert_eq!(
        stages(&events.drain()),
        [("implement".to_string(), "coder".to_string())]
    );
    // The pick is remembered as a combo, and it leaves the model default
    // alone: a stage's model is not the user's choice of model.
    assert_eq!(
        harness_runtime::models::selected_combo().as_deref(),
        Some("frugal")
    );
    assert!(service
        .set_session_combo(&chat, ComboChoice::Saved("nope".into()))
        .await
        .unwrap_err()
        .contains("no combo called"));

    // --- A small ask: the utility model says DIRECT, the coder answers. -----
    let check = reply(&mut server, "tiny", "TASK-SMALL", "DIRECT")
        .expect(1)
        .create_async()
        .await;
    let coded = reply(&mut server, "coder", "TASK-SMALL", "done")
        .expect(1)
        .create_async()
        .await;
    service
        .run_turn(&chat, "TASK-SMALL rename a variable".into(), vec![])
        .await
        .unwrap();
    check.assert_async().await;
    coded.assert_async().await;
    assert_eq!(
        ledger(&store, &chat),
        [
            row("implement", "plan_check", "tiny"),
            row("implement", "turn", "coder"),
        ]
    );
    assert!(stages(&events.drain()).is_empty(), "nothing moved");

    // --- A big ask: the check says PLAN, and the planner takes the turn. ----
    let check = reply(&mut server, "tiny", "TASK-BIG", "PLAN")
        .expect(1)
        .create_async()
        .await;
    let planned = reply(&mut server, "planner", "TASK-BIG", "the plan is written")
        .expect(1)
        .create_async()
        .await;
    service
        .run_turn(&chat, "TASK-BIG rebuild the importer".into(), vec![])
        .await
        .unwrap();
    check.assert_async().await;
    planned.assert_async().await;
    let seen = events.drain();
    assert_eq!(stages(&seen), [("plan".to_string(), "planner".to_string())]);
    assert!(notices(&seen).is_empty(), "the stage event says it");
    assert!(seen
        .iter()
        .any(|e| matches!(e, ProtocolEvent::PlanMode { on: true, .. })));
    let info = service.resume_session(&chat).await.unwrap().info;
    assert!(info.plan_mode);
    assert_eq!(info.model, "planner");
    assert_eq!(info.combo.unwrap().stage, "plan");

    let mut capped = frugal.clone();
    capped.max_usd = Some(0.25);
    let (_, locked) = service
        .update_session_combo(&chat, Scope::User, &frugal, &capped)
        .await
        .unwrap();
    assert!(locked.plan_mode);
    assert_eq!(locked.combo.unwrap().stage, "plan");
    service
        .update_session_combo(&chat, Scope::User, &capped, &frugal)
        .await
        .unwrap();

    // --- Approving the plan hands over to the coder, unchecked. -------------
    let plans = workspace.path().join(".oxen-harness/plans");
    std::fs::create_dir_all(&plans).unwrap();
    std::fs::write(plans.join("importer.md"), "## Approach\nPLAN-BODY").unwrap();
    // Another chat's plan is never offered on reload.
    assert!(service.pending_plan(&chat).await.unwrap().is_none());
    // A client can only name a plan in the plans directory: approving
    // returns the file's text, so anything else would be a way to read it.
    std::fs::write(workspace.path().join("secret.txt"), "token").unwrap();
    for escape in ["secret.txt", ".oxen-harness/plans/../../secret.txt"] {
        let refused = service
            .approve_plan(&chat, Some(escape), None)
            .await
            .unwrap_err();
        assert!(refused.contains("can't be approved as a plan"), "{refused}");
    }
    // Approving what the user was shown fails if the file says something
    // else now, and the plan is offered again as it reads.
    let stale = service
        .approve_plan(&chat, None, Some("## Approach\nAN OLDER DRAFT"))
        .await
        .unwrap_err();
    assert!(stale.contains("changed after it was shown"), "{stale}");
    let seen = events.drain();
    assert!(seen
        .iter()
        .any(|e| matches!(e, ProtocolEvent::PlanReady { text, .. } if text.contains("PLAN-BODY"))));
    assert!(service.resume_session(&chat).await.unwrap().info.plan_mode);
    let approved = service
        .approve_plan(&chat, None, Some("## Approach\nPLAN-BODY"))
        .await
        .unwrap();
    assert_eq!(approved.path, ".oxen-harness/plans/importer.md");
    let seen = events.drain();
    assert_eq!(
        stages(&seen),
        [("implement".to_string(), "coder".to_string())]
    );
    assert!(seen
        .iter()
        .any(|e| matches!(e, ProtocolEvent::PlanMode { on: false, .. })));
    // No mock answers `tiny` now: a plan check here would fail the turn's
    // expectations, so passing proves the approved plan skipped it.
    let built = reply(&mut server, "coder", "PLAN-BODY", "implemented")
        .expect(1)
        .create_async()
        .await;
    service
        .run_turn(&chat, approved.prompt, vec![])
        .await
        .unwrap();
    built.assert_async().await;
    assert_eq!(
        ledger(&store, &chat)[2..],
        [
            row("implement", "plan_check", "tiny"),
            row("plan", "turn", "planner"),
            row("implement", "turn", "coder"),
        ]
    );

    // --- A relaunch comes back at the same stage, tagged the same way. ------
    let relaunched = launch(
        &server.url(),
        store.clone(),
        workspace.path(),
        Arc::new(Events::default()),
    );
    let info = relaunched.resume_session(&chat).await.unwrap().info;
    assert_eq!(info.model, "coder");
    assert_eq!(info.combo.as_ref().unwrap().stage, "implement");
    let check = reply(&mut server, "tiny", "TASK-AGAIN", "DIRECT")
        .create_async()
        .await;
    let again = reply(&mut server, "coder", "TASK-AGAIN", "ok")
        .expect(1)
        .create_async()
        .await;
    relaunched
        .run_turn(&chat, "TASK-AGAIN tidy up".into(), vec![])
        .await
        .unwrap();
    again.assert_async().await;
    check.remove_async().await;
    assert_eq!(
        ledger(&store, &chat).last().unwrap(),
        &row("implement", "turn", "coder")
    );
    // New chats start on the combo the user last picked.
    let fresh = relaunched.new_session().await.unwrap();
    assert_eq!(fresh.model, "coder");
    assert_eq!(fresh.combo.unwrap().name, "frugal");

    // --- A retry continues at the recorded stage; it is not a new turn. -----
    // (Regression: the one-turn fix flag used to be spent by whatever turn
    // ran next, so a retried fix turn ran, and was billed, as implement.)
    let fixing = service.set_session_stage(&chat, "fix").await.unwrap();
    assert_eq!(fixing.combo.unwrap().stage, "fix");
    // Editing the active combo must preserve the pending fix turn.
    let mut renamed = frugal.clone();
    renamed.name = "renamed".into();
    let (entries, info) = service
        .update_session_combo(&chat, Scope::User, &frugal, &renamed)
        .await
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].combo, renamed);
    assert_eq!(info.combo.unwrap().name, "renamed");
    assert_eq!(
        harness_runtime::models::selected_combo().as_deref(),
        Some("renamed")
    );
    service
        .update_session_combo(&chat, Scope::User, &renamed, &frugal)
        .await
        .unwrap();
    let refused = server
        .mock("POST", "/chat/completions")
        .match_body(mockito::Matcher::Regex("TASK-FIX".into()))
        .with_status(400)
        .with_body(r#"{"error":{"title":"bad request"}}"#)
        .expect(1)
        .create_async()
        .await;
    assert!(service
        .run_turn(&chat, "TASK-FIX fix 1 and 3".into(), vec![])
        .await
        .is_err());
    refused.assert_async().await;
    refused.remove_async().await;
    let retried = reply(&mut server, "coder", "TASK-FIX", "fixed")
        .expect(1)
        .create_async()
        .await;
    service.retry_turn(&chat).await.unwrap();
    retried.assert_async().await;
    assert_eq!(
        ledger(&store, &chat).last().unwrap(),
        &row("fix", "turn", "coder")
    );
    // Review and verify are not stages a chat can sit in.
    assert!(service
        .set_session_stage(&chat, "verify")
        .await
        .unwrap_err()
        .contains("/code-review"));

    // --- Picking a single model leaves the combo. --------------------------
    let info = service.set_session_model(&chat, "solo").await.unwrap();
    assert_eq!((info.model.as_str(), info.combo), ("solo", None));
    assert_eq!(harness_runtime::models::selected_combo(), None);
    let solo = reply(&mut server, "solo", "TASK-SOLO", "fine")
        .expect(1)
        .create_async()
        .await;
    service
        .run_turn(&chat, "TASK-SOLO hello".into(), vec![])
        .await
        .unwrap();
    solo.assert_async().await;
    assert_eq!(
        ledger(&store, &chat).last().unwrap(),
        &row("", "turn", "solo")
    );

    // Only enabled steps appear in the chat. A hidden model stays configured.
    let solo = parse_inline("solo", "implement=coder,review=finder,steps=implement").unwrap();
    let info = service
        .set_session_combo(&chat, ComboChoice::Inline(solo))
        .await
        .unwrap();
    let seats = info.combo.unwrap().seats;
    assert_eq!(seats.len(), 1);
    assert_eq!(seats[0].stage, "implement");
    assert!(service.set_session_stage(&chat, "fix").await.is_err());
    assert!(service.set_plan_mode(&chat, true).await.is_err());
    service
        .set_session_combo(&chat, ComboChoice::Off)
        .await
        .unwrap();

    // --- Turning a combo off returns the chat to the model it came from. ---
    let other = service.new_session().await.unwrap().session_id;
    service
        .set_session_combo(&other, ComboChoice::Inline(frugal.clone()))
        .await
        .unwrap();
    let info = service
        .set_session_combo(&other, ComboChoice::Off)
        .await
        .unwrap();
    assert_eq!((info.model.as_str(), info.combo), ("solo", None));

    a_turn_that_could_not_start_keeps_its_message(&mut server, store.clone()).await;
    a_reopened_planning_chat_can_be_moved_off_plan(&server.url(), store.clone()).await;
    auto_run(&mut server, &home, store).await;
}

/// The planning model can't be reached when the plan check picks it, so the
/// turn fails before anything is in the transcript. Retry must send the
/// message the user typed, and a new message must not make it disappear.
async fn a_turn_that_could_not_start_keeps_its_message(
    server: &mut mockito::Server,
    store: Arc<HistoryStore>,
) {
    let workspace = tempfile::tempdir().unwrap();
    let url = server.url();
    let reachable = Arc::new(AtomicBool::new(false));
    let up = reachable.clone();
    let service = SessionService::builder(Arc::new(Events::default()))
        .store(store.clone())
        .cloud_model("base-model")
        .active_project(workspace.path())
        .client_factory(move |model| {
            if model == "planner" && !up.load(Ordering::SeqCst) {
                return Err("planner is unreachable".to_string());
            }
            Ok(OxenClient::new(url.clone(), "sk-test", model))
        })
        .build();
    let chat = service.new_session().await.unwrap().session_id;
    let combo = parse_inline("flaky", "plan=planner,implement=coder,smol=tiny,smart").unwrap();
    service
        .set_session_combo(&chat, ComboChoice::Inline(combo))
        .await
        .unwrap();
    let count = |needle: &str| {
        store
            .messages(&chat)
            .unwrap()
            .iter()
            .filter(|message| message.to_string().contains(needle))
            .count()
    };
    let _check = reply(server, "tiny", "LOST-", "PLAN").create_async().await;

    let error = service
        .run_turn(&chat, "LOST-ONE rebuild it".into(), vec![])
        .await
        .unwrap_err();
    assert!(error.contains("planner is unreachable"), "{error}");
    // Still down: retrying fails the same way and keeps the message.
    assert!(service.retry_turn(&chat).await.is_err());
    assert_eq!(count("LOST-ONE"), 0);

    reachable.store(true, Ordering::SeqCst);
    let planned = reply(server, "planner", "LOST-ONE", "planned")
        .expect(1)
        .create_async()
        .await;
    service.retry_turn(&chat).await.unwrap();
    planned.assert_async().await;
    assert_eq!(count("LOST-ONE"), 1, "sent once, not once per attempt");

    // A new message instead of a retry: both reach the model, in order.
    service.set_plan_mode(&chat, false).await.unwrap();
    reachable.store(false, Ordering::SeqCst);
    assert!(service
        .run_turn(&chat, "LOST-TWO and this".into(), vec![])
        .await
        .is_err());
    reachable.store(true, Ordering::SeqCst);
    let both = reply(server, "planner", "LOST-TWO.*LOST-THREE", "planned both")
        .expect(1)
        .create_async()
        .await;
    service
        .run_turn(&chat, "LOST-THREE and that".into(), vec![])
        .await
        .unwrap();
    both.assert_async().await;
    assert_eq!((count("LOST-TWO"), count("LOST-THREE")), (1, 1));
}

/// A chat left in plan mode, then opened after a restart: its agent is
/// rebuilt without the latch. Moving it to implement must clear the recorded
/// lock too, or the next turn locks the tree again.
async fn a_reopened_planning_chat_can_be_moved_off_plan(url: &str, store: Arc<HistoryStore>) {
    let workspace = tempfile::tempdir().unwrap();
    let open = || {
        launch(
            url,
            store.clone(),
            workspace.path(),
            Arc::new(Events::default()),
        )
    };
    let first = open();
    let chat = first.new_session().await.unwrap().session_id;
    let combo = parse_inline("cold", "plan=planner,implement=coder").unwrap();
    first
        .set_session_combo(&chat, ComboChoice::Inline(combo.clone()))
        .await
        .unwrap();
    first.set_plan_mode(&chat, true).await.unwrap();

    // Switching combos on the reopened chat keeps it planning.
    let info = open()
        .set_session_combo(&chat, ComboChoice::Inline(combo))
        .await
        .unwrap();
    assert!(info.plan_mode);
    assert_eq!(info.combo.unwrap().stage, "plan");

    let reopened = open();
    assert!(reopened.resume_session(&chat).await.unwrap().info.plan_mode);
    let info = reopened
        .set_session_stage(&chat, "implement")
        .await
        .unwrap();
    assert!(!info.plan_mode);
    assert_eq!(info.model, "coder");
    let recorded: Option<bool> = store
        .session_state(&chat, harness_store::PLAN_MODE_STATE)
        .unwrap();
    assert_eq!(recorded, None);
}

/// An auto combo, start to finish, in a real git checkout: the plan is
/// approved without asking, the implementing turn's changes are reviewed, and
/// the findings are fixed, each stage on its own model and its own ledger
/// line. Then the same run under a dollar cap it has already passed.
async fn auto_run(
    server: &mut mockito::Server,
    home: &tempfile::TempDir,
    store: Arc<HistoryStore>,
) {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path().to_path_buf();
    std::fs::write(root.join("a.rs"), "fn a() {}\n").unwrap();
    if !(git(&root, &["init", "-q"])
        && git(&root, &["add", "."])
        && git(&root, &["commit", "-qm", "init"]))
    {
        eprintln!("skipping the auto run: git is not available");
        return;
    }
    // The planner really writes its plan here. Snapshotting the workspace
    // before a turn's first edit is not what this scenario checks, and it
    // shells out to git for each writing turn.
    std::fs::write(
        home.path().join("limits.json"),
        r#"{"schema_version":1,"workspace_checkpoints":false}"#,
    )
    .unwrap();
    // Rates on record, so every call's cost is frozen and the cap can bite.
    let rate = harness_core::pricing::ModelPricing {
        input_cost_per_token: 0.000_001,
        output_cost_per_token: 0.000_002,
        cached_input_cost_per_token: None,
    };
    harness_local::rates::record(
        ["planner", "coder", "finder", "tiny"]
            .into_iter()
            .map(|m| (m.to_string(), rate)),
    );

    let events = Arc::new(Events::default());
    let service = launch(&server.url(), store.clone(), &root, events.clone());
    let chat = service.new_session().await.unwrap().session_id;
    let night = parse_inline(
        "night",
        "plan=planner,implement=coder,review=finder,smol=tiny,auto",
    )
    .unwrap();
    service
        .set_session_combo(&chat, ComboChoice::Inline(night.clone()))
        .await
        .unwrap();
    // An unsaved combo is not remembered as the default for new chats.
    assert_eq!(harness_runtime::models::selected_combo(), None);
    events.drain();

    let check = reply(server, "tiny", "AUTO-TASK", "PLAN")
        .expect(0)
        .create_async()
        .await;
    // Another chat in the same workspace saved a plan a moment ago. It is
    // newer than anything this chat has written, and must not be mistaken
    // for this chat's plan.
    std::fs::create_dir_all(root.join(".oxen-harness/plans")).unwrap();
    std::fs::write(
        root.join(".oxen-harness/plans/someone-elses.md"),
        "## Approach\nNOT-THIS-CHATS-PLAN",
    )
    .unwrap();
    let (planner, planned) = planner_writes(server, "AUTO-TASK", "auto.md", "AUTO-PLAN-BODY").await;
    // The coder "edits" a file as a side effect of being called: what its
    // tools would have done.
    // A brand-new file, which `git diff` alone doesn't show.
    let edited = root.join("b.rs");
    let coder = server
        .mock("POST", "/chat/completions")
        .match_body(mockito::Matcher::AllOf(vec![
            mockito::Matcher::Regex(r#""model":"coder""#.into()),
            mockito::Matcher::Regex("AUTO-PLAN-BODY".into()),
        ]))
        .with_status(200)
        .with_header("content-type", "text/event-stream")
        .with_body_from_request(move |_| {
            std::fs::write(&edited, "fn b() { broken() }\n").unwrap();
            sse("implemented the plan").into_bytes()
        })
        // The implementing turn, then the fix turn on the same model.
        .expect(2)
        .create_async()
        .await;
    // Every reviewer (three finders, the verifier, the reporter) is the
    // finder model; the last reply is parsed as the report.
    let report = r#"{"findings":[{"title":"broken() is undefined","file":"b.rs","line":1,"priority":1,"verdict":"CONFIRMED","body":"No such function.","failure_scenario":"any build fails"}],"overall_correctness":"incorrect","overall_explanation":"One confirmed bug."}"#;
    let reviewers = reply(server, "finder", r"b\.rs", report)
        .expect(5)
        .create_async()
        .await;

    service
        .run_turn(&chat, "AUTO-TASK add the feature".into(), vec![])
        .await
        .unwrap();
    planner.assert_async().await;
    planned.assert_async().await;
    coder.assert_async().await;
    reviewers.assert_async().await;

    let seen = events.drain();
    assert_eq!(
        stages(&seen),
        [
            ("plan".to_string(), "planner".to_string()),
            ("implement".to_string(), "coder".to_string()),
            // Fix inherits the implementing model: a stage change, no swap.
            ("fix".to_string(), "coder".to_string()),
        ]
    );
    assert!(seen
        .iter()
        .any(|e| matches!(e, ProtocolEvent::PlanReady { path, text, .. }
            if path == ".oxen-harness/plans/auto.md" && text.contains("AUTO-PLAN-BODY"))));
    assert!(notices(&seen).is_empty(), "the stage events say it");
    // The review names the model behind each step as it starts.
    let steps: Vec<_> = seen
        .iter()
        .filter_map(|e| match e {
            ProtocolEvent::ReviewProgress { stage, model, .. } => {
                Some((stage.as_deref()?, model.as_deref()?))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        steps,
        [
            ("review", "finder"),
            ("verify", "finder"),
            ("review", "finder")
        ]
    );
    // And the reopened chat says the same from the ledger.
    let view = service.resume_session(&chat).await.unwrap();
    let ran: Vec<_> = view
        .stages
        .iter()
        .map(|r| (r.stage.as_str(), r.model.as_str()))
        .collect();
    assert_eq!(
        ran,
        [
            ("plan", "planner"),
            ("implement", "coder"),
            ("review", "finder"),
            ("verify", "finder"),
            ("fix", "coder"),
        ]
    );
    for run in &view.stages {
        assert_eq!(view.messages[run.message]["role"], "user", "{run:?}");
    }

    // One report, cut by stage: every stage that ran is its own line, priced.
    let slices = store
        .usage_report(
            &UsageFilter {
                tree: Some(&chat),
                ..Default::default()
            },
            UsageGroup::Stage,
        )
        .unwrap();
    let report = harness_store::spend::price_report(&slices, true, |_| None);
    let mut by_stage: Vec<(String, usize)> = report
        .lines
        .iter()
        .map(|l| (l.key.clone(), l.spend.calls))
        .collect();
    by_stage.sort();
    assert_eq!(
        by_stage,
        [
            ("fix".to_string(), 1),
            ("implement".to_string(), 1),
            // The call that wrote the plan file, and the reply after it.
            ("plan".to_string(), 2),
            // Three finders and the reporter.
            ("review".to_string(), 4),
            ("verify".to_string(), 1),
        ]
    );
    assert!(report.total.price.is_complete(), "{:?}", report.total.price);
    let total = report.total.price.usd().unwrap();
    check.assert_async().await;
    // Nine calls of 1,000 prompt and 100 completion tokens at $1/M and $2/M.
    assert!((total - 9.0 * 0.0012).abs() < 1e-9, "{total}");
    // A fix turn doesn't set off another review.
    std::fs::remove_file(root.join("b.rs")).unwrap();

    // --- The same combo under a cap the planning turn already exceeds. -----
    let capped = service.new_session().await.unwrap().session_id;
    let mut tight = night;
    tight.name = "tight".into();
    tight.max_usd = Some(0.000_001);
    service
        .set_session_combo(&capped, ComboChoice::Inline(tight))
        .await
        .unwrap();
    events.drain();
    let _planner = planner_writes(server, "CAPPED-TASK", "capped.md", "CAPPED-PLAN-BODY").await;
    let never = reply(server, "coder", "CAPPED-PLAN-BODY", "should not run")
        .expect(0)
        .create_async()
        .await;
    service
        .run_turn(&capped, "CAPPED-TASK add another".into(), vec![])
        .await
        .unwrap();
    never.assert_async().await;
    let seen = events.drain();
    assert!(
        notices(&seen).contains(&"combo_cap".to_string()),
        "{seen:?}"
    );
    // The plan is still offered: the user can approve it by hand.
    assert!(seen
        .iter()
        .any(|e| matches!(e, ProtocolEvent::PlanReady { .. })));
    assert!(
        service
            .resume_session(&capped)
            .await
            .unwrap()
            .info
            .plan_mode
    );
    let reopened = launch(&server.url(), store, &root, Arc::new(Events::default()));
    let plan = reopened.pending_plan(&capped).await.unwrap().unwrap();
    assert_eq!(plan.path, ".oxen-harness/plans/capped.md");
    assert!(plan.text.contains("CAPPED-PLAN-BODY"));
    assert!(reopened.pending_plan(&chat).await.unwrap().is_none());
    let _ = home;
}
