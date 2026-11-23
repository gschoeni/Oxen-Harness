//! One workspace checkpoint per turn, taken just before the turn first
//! changes a file.
//!
//! A turn that only reads costs nothing. The first exclusive tool call of a
//! turn — the root's, or any lane's under it — snapshots the workspace under
//! the root session's turn (see [`harness_checkpoint`]), so a rewind to that
//! turn can put the files back. Lanes share the handle through
//! [`crate::AgentConfig::checkpoints`], which is why the turn's identity
//! lives here and not on the agent: a lane has its own session and seq.

use std::sync::Arc;
use std::time::Duration;

use harness_checkpoint::{Capture, CheckpointStore, CAPTURE_BUDGET};
use tokio::sync::Mutex;

/// The turn in flight, and whether its checkpoint has been attempted.
struct TurnMark {
    session: String,
    turn_seq: i64,
    attempted: bool,
}

/// The checkpoint handle a root agent and its lanes share.
pub struct TurnCheckpoints {
    store: CheckpointStore,
    budget: Duration,
    /// Held across the capture, so two lanes that reach their first edit
    /// together take one checkpoint and the second waits for it.
    turn: Mutex<Option<TurnMark>>,
}

impl std::fmt::Debug for TurnCheckpoints {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnCheckpoints")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl TurnCheckpoints {
    pub fn new(store: CheckpointStore) -> Arc<Self> {
        Self::with_budget(store, CAPTURE_BUDGET)
    }

    /// As [`Self::new`], with how long a capture may hold up a tool call.
    pub fn with_budget(store: CheckpointStore, budget: Duration) -> Arc<Self> {
        Arc::new(Self {
            store,
            budget,
            turn: Mutex::new(None),
        })
    }

    /// Checkpoints for the workspace at `root`, or `None` when it can't have
    /// any (a home or root directory, an unresolvable state directory). The
    /// reason is logged rather than returned: a session without checkpoints
    /// is still a session.
    pub fn for_workspace(root: &std::path::Path) -> Option<Arc<Self>> {
        match CheckpointStore::open(root) {
            Ok(store) => Some(Self::new(store)),
            Err(e) => {
                tracing::info!("workspace checkpoints are off: {e}");
                None
            }
        }
    }

    /// The store the checkpoints land in, for a host's rewind.
    pub fn store(&self) -> &CheckpointStore {
        &self.store
    }

    /// A root turn started: the next mutation checkpoints under it.
    pub(crate) async fn begin(&self, session: &str, turn_seq: i64) {
        *self.turn.lock().await = Some(TurnMark {
            session: session.to_string(),
            turn_seq,
            attempted: false,
        });
    }

    /// Called before an exclusive tool runs. Takes the turn's checkpoint the
    /// first time and is free after that. `Err` carries why the turn has no
    /// checkpoint, for the user: the tool call proceeds either way, because a
    /// missing safety net is no reason to refuse work the user asked for.
    pub(crate) async fn before_mutation(&self) -> Result<(), String> {
        let mut turn = self.turn.lock().await;
        let Some(mark) = turn.as_mut().filter(|mark| !mark.attempted) else {
            return Ok(());
        };
        mark.attempted = true;
        match self
            .store
            .capture(&mark.session, mark.turn_seq, self.budget)
            .await
        {
            Ok(Capture::Taken(_)) => Ok(()),
            Ok(Capture::TooSlow) => Err(format!(
                "snapshotting the workspace took longer than {}s, so this turn's file changes \
                 can't be rewound; the snapshot is finishing in the background and later turns \
                 will have one",
                self.budget.as_secs()
            )),
            Err(e) => Err(format!("this turn's file changes can't be rewound: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use harness_llm::OxenClient;
    use harness_store::HistoryStore;
    use harness_tools::{CallContext, Concurrency, ToolError, ToolRegistry, TypedTool};

    use super::*;
    use crate::test_support::{sse_prose, sse_tool_call, test_session};
    use crate::{Agent, AgentConfig, AgentEvent};

    /// Overwrites `notes.txt` — the stand-in for any tool that edits files.
    struct ScribbleTool(PathBuf);
    #[derive(serde::Deserialize, schemars::JsonSchema)]
    struct ScribbleArgs {}
    #[async_trait::async_trait]
    impl TypedTool for ScribbleTool {
        const NAME: &'static str = "scribble";
        type Args = ScribbleArgs;
        fn description(&self) -> &str {
            "overwrite the notes"
        }
        fn concurrency(&self) -> Concurrency {
            Concurrency::Exclusive
        }
        async fn run(&self, _: ScribbleArgs, _: &CallContext) -> Result<String, ToolError> {
            std::fs::write(self.0.join("notes.txt"), "scribbled")?;
            Ok("scribbled".into())
        }
    }

    async fn reply(server: &mut mockito::ServerGuard, body: String) {
        server
            .mock("POST", "/chat/completions")
            .with_status(200)
            .with_header("content-type", "text/event-stream")
            .with_body(body)
            .expect(1)
            .create_async()
            .await;
    }

    struct Fixture {
        _dirs: (tempfile::TempDir, tempfile::TempDir),
        workspace: PathBuf,
        checkpoints: Arc<TurnCheckpoints>,
    }

    fn fixture(budget: Duration) -> Fixture {
        let workspace = tempfile::tempdir().unwrap();
        let shadow = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join("notes.txt"), "original").unwrap();
        let store = CheckpointStore::at(workspace.path(), &shadow.path().join("repo")).unwrap();
        Fixture {
            workspace: workspace.path().to_path_buf(),
            checkpoints: TurnCheckpoints::with_budget(store, budget),
            _dirs: (workspace, shadow),
        }
    }

    fn agent(fx: &Fixture, server: &mockito::ServerGuard) -> (Agent, Arc<HistoryStore>, String) {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "claude-opus-4-8");
        let mut tools = ToolRegistry::new();
        tools.register_typed(ScribbleTool(fx.workspace.clone()));
        let config = AgentConfig {
            system_prompt: None,
            checkpoints: Some(fx.checkpoints.clone()),
            ..AgentConfig::default()
        };
        let client = OxenClient::new(server.url(), "key", "claude-opus-4-8");
        let agent = Agent::new(client, tools, store.clone(), session.clone(), config).unwrap();
        (agent, store, session)
    }

    #[tokio::test]
    async fn a_turn_is_checkpointed_before_its_first_edit_and_a_reading_turn_is_not() {
        let fx = fixture(CAPTURE_BUDGET);
        let mut server = mockito::Server::new_async().await;
        // Turn one only talks; turn two edits twice.
        reply(&mut server, sse_prose("hello")).await;
        let (mut agent, store, session) = agent(&fx, &server);
        agent.run_turn("hi", |_| {}).await.unwrap();
        assert!(fx
            .checkpoints
            .store()
            .list(&session)
            .await
            .unwrap()
            .is_empty());

        server.reset();
        reply(
            &mut server,
            sse_tool_call("c1", "scribble", serde_json::json!({})),
        )
        .await;
        reply(
            &mut server,
            sse_tool_call("c2", "scribble", serde_json::json!({})),
        )
        .await;
        reply(&mut server, sse_prose("done")).await;
        let mut skipped = Vec::new();
        agent
            .run_turn("scribble twice", |event| {
                if let AgentEvent::CheckpointSkipped { reason } = event {
                    skipped.push(reason.clone());
                }
            })
            .await
            .unwrap();
        assert_eq!(skipped, Vec::<String>::new());

        let (turn_seq, _) = store.user_turns(&session).unwrap().pop().unwrap();
        let taken = fx.checkpoints.store().list(&session).await.unwrap();
        assert_eq!(
            taken.iter().map(|c| c.turn_seq).collect::<Vec<_>>(),
            [turn_seq]
        );

        // The checkpoint holds the files from before the turn's first edit.
        fx.checkpoints
            .store()
            .rewind(&session, turn_seq)
            .await
            .unwrap()
            .unwrap();
        let notes = std::fs::read_to_string(fx.workspace.join("notes.txt")).unwrap();
        assert_eq!(notes, "original");
    }

    #[tokio::test]
    async fn a_checkpoint_that_runs_out_of_time_is_reported_and_the_edit_still_runs() {
        let fx = fixture(Duration::ZERO);
        let mut server = mockito::Server::new_async().await;
        reply(
            &mut server,
            sse_tool_call("c1", "scribble", serde_json::json!({})),
        )
        .await;
        reply(&mut server, sse_prose("done")).await;
        let (mut agent, _store, session) = agent(&fx, &server);

        let mut skipped = Vec::new();
        agent
            .run_turn("scribble", |event| {
                if let AgentEvent::CheckpointSkipped { reason } = event {
                    skipped.push(reason.clone());
                }
            })
            .await
            .unwrap();

        assert_eq!(skipped.len(), 1, "{skipped:?}");
        assert!(skipped[0].contains("can't be rewound"), "{skipped:?}");
        let notes = std::fs::read_to_string(fx.workspace.join("notes.txt")).unwrap();
        assert_eq!(notes, "scribbled");
        assert!(fx
            .checkpoints
            .store()
            .list(&session)
            .await
            .unwrap()
            .is_empty());
    }
}
