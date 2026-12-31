//! Plan mode: research read-only, write a plan, run it once it's approved.
//!
//! While plan mode is on the permission gate holds the working tree
//! read-only (see `harness_permissions::PermissionGate::set_plan_mode`) and
//! the model researches, then writes an execution plan to
//! `.oxen-harness/plans/`, the only path it can still write. Approving that
//! file turns the latch off and yields the prompt that runs the plan as the
//! authoritative brief.
//!
//! The mechanics live here so every front end (the CLI's `/plan`, the
//! desktop's plan button, a combo's plan stage) behaves the same way.

use std::path::{Path, PathBuf};

use harness_llm::types::ToolCall;
use harness_tools::fs::{EDIT_FILE_TOOL, WRITE_FILE_TOOL};

use crate::{plan_approved_prompt, Agent, AgentError, PLAN_MODE_ENTER, PLAN_MODE_EXIT};

/// Paired with [`PLAN_MODE_ENTER`] in the stored conversation.
pub const PLAN_MODE_ENTER_ACK: &str =
    "Understood — plan mode is on. I'll explore read-only and write the plan to \
    `.oxen-harness/plans/` before touching anything.";

/// Paired with [`PLAN_MODE_EXIT`] in the stored conversation.
pub const PLAN_MODE_EXIT_ACK: &str =
    "Understood — plan mode is off. I won't start any work until you ask.";

/// Plan mode's one writable directory, relative to the workspace root. Must
/// match the gate's own allowance in `harness-permissions`.
pub const PLANS_DIR: &str = ".oxen-harness/plans";

/// An approved plan, ready to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovedPlan {
    /// The plan file, relative to the workspace.
    pub path: String,
    /// The prompt that executes it: run this as the next turn.
    pub prompt: String,
}

/// Why plan mode couldn't be changed.
#[derive(Debug, thiserror::Error)]
pub enum PlanModeError {
    /// Without a gate "plan mode" would be an instruction the model could
    /// simply ignore, which is worse than saying so.
    #[error("plan mode needs the permission gate, and this session has none")]
    NoGate,
    #[error("no plan found: turn plan mode on and let the model write one to {PLANS_DIR}/")]
    NoPlan,
    /// A front end that takes a plan path from a client may only approve
    /// files in the plans directory: approving returns the file's text.
    #[error("{path} isn't in {PLANS_DIR}/, so it can't be approved as a plan")]
    OutsidePlans { path: String },
    /// The plan on disk is not the one the user was shown.
    #[error("the plan at {path} changed after it was shown; read it again before approving")]
    Changed { path: String },
    #[error("reading the plan at {path}: {source}")]
    Unreadable {
        path: String,
        source: std::io::Error,
    },
    #[error(transparent)]
    Agent(#[from] AgentError),
}

impl Agent {
    /// Whether the tree is held read-only for planning.
    pub fn plan_mode(&self) -> bool {
        self.permission_gate().is_some_and(|gate| gate.plan_mode())
    }

    /// Lock the tree and tell the model to research and write a plan.
    /// A no-op when plan mode is already on.
    pub fn enter_plan_mode(&mut self) -> Result<(), PlanModeError> {
        let gate = self
            .permission_gate()
            .cloned()
            .ok_or(PlanModeError::NoGate)?;
        if gate.plan_mode() {
            return Ok(());
        }
        gate.set_plan_mode(true);
        self.inject_exchange(PLAN_MODE_ENTER, PLAN_MODE_ENTER_ACK)?;
        Ok(())
    }

    /// Unlock the tree without approving anything. A no-op when plan mode is
    /// already off.
    pub fn leave_plan_mode(&mut self) -> Result<(), PlanModeError> {
        let gate = self
            .permission_gate()
            .cloned()
            .ok_or(PlanModeError::NoGate)?;
        if !gate.plan_mode() {
            return Ok(());
        }
        gate.set_plan_mode(false);
        self.inject_exchange(PLAN_MODE_EXIT, PLAN_MODE_EXIT_ACK)?;
        Ok(())
    }

    /// Approve the plan at `given` (relative to `workspace`, or absolute),
    /// or the newest plan on disk: unlock the tree and return the prompt
    /// that runs it. The latch comes off first, since the approved turn is
    /// the work and must not trip over the mode that produced the plan.
    pub fn approve_plan(
        &mut self,
        workspace: &Path,
        given: Option<&str>,
    ) -> Result<ApprovedPlan, PlanModeError> {
        let gate = self
            .permission_gate()
            .cloned()
            .ok_or(PlanModeError::NoGate)?;
        let path = resolve_plan(workspace, given).ok_or(PlanModeError::NoPlan)?;
        let text = read_plan(&path)?;
        let shown = display_plan(workspace, &path);
        gate.set_plan_mode(false);
        Ok(ApprovedPlan {
            prompt: plan_approved_prompt(&shown, &text),
            path: shown,
        })
    }
}

/// `given` as a plan file inside `workspace`'s plans directory, or why not.
/// Symlinks are followed before the check, so a link in the plans directory
/// that points elsewhere is refused like any other outside path. For front
/// ends that take the path from a client: the CLI's own `/plan approve PATH`
/// is the user naming a file on their machine, and stays unrestricted.
pub fn confined_plan(workspace: &Path, given: &str) -> Result<PathBuf, PlanModeError> {
    let outside = || PlanModeError::OutsidePlans {
        path: given.to_string(),
    };
    let path = resolve_plan(workspace, Some(given)).ok_or(PlanModeError::NoPlan)?;
    let real = path.canonicalize().map_err(|_| outside())?;
    let plans = workspace
        .join(PLANS_DIR)
        .canonicalize()
        .map_err(|_| outside())?;
    // The path as given, not the resolved one: it is what gets shown, and a
    // workspace reached through a link should still read as that workspace.
    if real.starts_with(&plans) {
        Ok(path)
    } else {
        Err(outside())
    }
}

impl Agent {
    /// The plan file this agent's latest turn wrote, if it wrote one: the
    /// last write or edit of the turn that succeeded on a file in the plans
    /// directory. Reading an old plan, or failing to change one, doesn't
    /// make it this turn's. Read from the agent's own transcript, so another
    /// chat planning in the same workspace at the same time can never have
    /// its plan mistaken for this one's.
    pub fn plan_written_this_turn(&self, workspace: &Path) -> Option<PathBuf> {
        let turn = || {
            self.messages()
                .iter()
                .rev()
                .take_while(|message| message.role != "user")
        };
        let succeeded = |call: &ToolCall| {
            turn()
                .find(|message| message.tool_call_id.as_deref() == Some(call.id.as_str()))
                .and_then(|result| result.content_text())
                .is_some_and(|text| !text.starts_with("tool error"))
        };
        turn()
            .filter_map(|message| message.tool_calls.as_ref())
            .flat_map(|calls| calls.iter().rev())
            .filter(|call| {
                matches!(
                    call.function.name.as_str(),
                    WRITE_FILE_TOOL | EDIT_FILE_TOOL
                ) && succeeded(call)
            })
            .filter_map(|call| call.function.parsed_arguments().ok())
            .filter_map(|args| args.get("path")?.as_str().map(str::to_owned))
            .find_map(|path| confined_plan(workspace, &path).ok())
    }
}

/// The text of the plan at `path`.
pub fn read_plan(path: &Path) -> Result<String, PlanModeError> {
    std::fs::read_to_string(path).map_err(|source| PlanModeError::Unreadable {
        path: path.display().to_string(),
        source,
    })
}

/// A plan path as the user (and the model) should see it: workspace-relative.
pub fn display_plan(workspace: &Path, path: &Path) -> String {
    path.strip_prefix(workspace)
        .unwrap_or(path)
        .display()
        .to_string()
}

/// The plan file to act on: the given path (relative to the workspace, or
/// absolute), else the most recently modified file in the plans directory.
pub fn resolve_plan(workspace: &Path, given: Option<&str>) -> Option<PathBuf> {
    match given {
        Some(given) => {
            let path = Path::new(given);
            let path = if path.is_absolute() {
                path.to_path_buf()
            } else {
                workspace.join(path)
            };
            path.is_file().then_some(path)
        }
        None => newest_plan(&workspace.join(PLANS_DIR)),
    }
}

/// The newest plan on disk. Ties break on the file name, so the answer is
/// stable when two plans share a timestamp (coarse filesystem clocks make that
/// likelier than it sounds).
pub fn newest_plan(dir: &Path) -> Option<PathBuf> {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        if best
            .as_ref()
            .is_none_or(|(best_time, best_path)| (modified, &path) > (*best_time, best_path))
        {
            best = Some((modified, path));
        }
    }
    best.map(|(_, path)| path)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use harness_llm::OxenClient;
    use harness_store::HistoryStore;
    use harness_tools::ToolRegistry;

    use super::*;
    use crate::test_support::test_session;
    use crate::AgentConfig;

    struct NeverAsk;

    #[async_trait::async_trait]
    impl harness_permissions::CommandApprover for NeverAsk {
        async fn approve(
            &self,
            _request: &harness_permissions::ApprovalRequest,
        ) -> Result<Option<harness_permissions::ApprovalDecision>, String> {
            Ok(Some(harness_permissions::ApprovalDecision::Deny))
        }
    }

    fn agent(workspace: &Path, gated: bool) -> Agent {
        let store = Arc::new(HistoryStore::open_in_memory().unwrap());
        let session = test_session(&store, "m");
        Agent::new(
            OxenClient::new("http://127.0.0.1:1", "k", "m"),
            ToolRegistry::new(),
            store,
            session,
            AgentConfig {
                system_prompt: None,
                permissions: gated.then(|| {
                    Arc::new(harness_permissions::PermissionGate::new(
                        workspace,
                        Arc::new(NeverAsk),
                    ))
                }),
                ..AgentConfig::default()
            },
        )
        .unwrap()
    }

    #[test]
    fn plan_mode_locks_tells_the_model_once_and_approval_unlocks() {
        let ws = tempfile::tempdir().unwrap();
        let mut agent = agent(ws.path(), true);
        assert!(!agent.plan_mode());

        agent.enter_plan_mode().unwrap();
        assert!(agent.plan_mode());
        let told = agent.messages().len();
        // Turning it on twice must not tell the model twice.
        agent.enter_plan_mode().unwrap();
        assert_eq!(agent.messages().len(), told);

        // Nothing written yet: approval is refused and the tree stays locked.
        assert!(matches!(
            agent.approve_plan(ws.path(), None),
            Err(PlanModeError::NoPlan)
        ));
        assert!(agent.plan_mode());

        let dir = ws.path().join(PLANS_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("add-cache.md"), "## Approach\nAdd the cache.").unwrap();
        let approved = agent.approve_plan(ws.path(), None).unwrap();
        assert_eq!(approved.path, ".oxen-harness/plans/add-cache.md");
        assert!(approved.prompt.contains("Add the cache."));
        assert!(approved.prompt.contains("<approved-plan"));
        assert!(
            !agent.plan_mode(),
            "the approved turn must be able to write"
        );
    }

    #[test]
    fn leaving_without_approving_unlocks_and_says_it_is_not_an_approval() {
        let ws = tempfile::tempdir().unwrap();
        let mut agent = agent(ws.path(), true);
        // Already off: nothing to say.
        agent.leave_plan_mode().unwrap();
        let before = agent.messages().len();
        agent.enter_plan_mode().unwrap();
        agent.leave_plan_mode().unwrap();
        assert!(!agent.plan_mode());
        assert_eq!(agent.messages().len(), before + 4);
    }

    #[test]
    fn a_session_with_no_gate_refuses_plan_mode_instead_of_pretending() {
        let ws = tempfile::tempdir().unwrap();
        let mut agent = agent(ws.path(), false);
        assert!(matches!(
            agent.enter_plan_mode(),
            Err(PlanModeError::NoGate)
        ));
        assert!(!agent.plan_mode());
    }

    #[test]
    fn only_a_file_inside_the_plans_directory_is_a_plan_a_client_can_name() {
        let ws = tempfile::tempdir().unwrap();
        let dir = ws.path().join(PLANS_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ok.md"), "# ok").unwrap();
        std::fs::write(ws.path().join("secret.txt"), "token").unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("passwd"), "root").unwrap();

        assert!(confined_plan(ws.path(), ".oxen-harness/plans/ok.md").is_ok());
        for escape in [
            "secret.txt".to_string(),
            ".oxen-harness/plans/../../secret.txt".to_string(),
            outside.path().join("passwd").display().to_string(),
        ] {
            assert!(
                matches!(
                    confined_plan(ws.path(), &escape),
                    Err(PlanModeError::OutsidePlans { .. })
                ),
                "{escape}"
            );
        }
        // A link inside the plans directory that points out of it.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(ws.path().join("secret.txt"), dir.join("link.md")).unwrap();
            assert!(matches!(
                confined_plan(ws.path(), ".oxen-harness/plans/link.md"),
                Err(PlanModeError::OutsidePlans { .. })
            ));
        }
        assert!(matches!(
            confined_plan(ws.path(), ".oxen-harness/plans/missing.md"),
            Err(PlanModeError::NoPlan)
        ));
    }

    #[test]
    fn a_turns_plan_is_the_one_its_own_tool_calls_wrote() {
        use harness_llm::types::FunctionCall;
        use harness_llm::ChatMessage;

        let ws = tempfile::tempdir().unwrap();
        let dir = ws.path().join(PLANS_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("mine.md"), "# mine").unwrap();
        // Another chat, planning in the same workspace, wrote this one later.
        std::fs::write(dir.join("theirs.md"), "# theirs").unwrap();
        let mut agent = agent(ws.path(), false);
        let call = |id: &str, tool: &str, path: &str| ToolCall {
            id: id.into(),
            kind: "function".into(),
            function: FunctionCall {
                name: tool.into(),
                arguments: serde_json::json!({ "path": path, "content": "x" }).to_string(),
            },
        };

        // An earlier turn wrote a plan; this turn wrote none.
        agent.inject_exchange("plan it", "done").unwrap();
        assert_eq!(agent.plan_written_this_turn(ws.path()), None);

        let mut turn = |calls: Vec<(ToolCall, &str)>| {
            agent.push(ChatMessage::user("plan the cache")).unwrap();
            let (calls, results): (Vec<_>, Vec<_>) = calls
                .into_iter()
                .map(|(call, result)| {
                    let result = ChatMessage::tool_result(call.id.clone(), result);
                    (call, result)
                })
                .unzip();
            agent
                .push(ChatMessage::assistant_with_tools(String::new(), calls))
                .unwrap();
            for result in results {
                agent.push(result).unwrap();
            }
            agent.push(ChatMessage::assistant("Done.")).unwrap();
            agent.plan_written_this_turn(ws.path())
        };
        const MINE: &str = ".oxen-harness/plans/mine.md";
        const THEIRS: &str = ".oxen-harness/plans/theirs.md";

        // Reading an old plan, or failing to change it, writes no plan.
        assert_eq!(turn(vec![(call("c1", "read_file", MINE), "# mine")]), None);
        assert_eq!(
            turn(vec![(
                call("c2", "edit_file", MINE),
                "tool error: old_string not found"
            )]),
            None
        );
        // The plan written is the turn's, even when another is read after it.
        let plan = turn(vec![
            (call("c3", "write_file", "src/lib.rs"), "wrote 1 byte"),
            (call("c4", "write_file", MINE), "wrote 1 byte"),
            (call("c5", "read_file", THEIRS), "# theirs"),
        ])
        .unwrap();
        assert!(plan.ends_with(MINE), "{plan:?}");
        // Revising a plan counts as writing it.
        let plan = turn(vec![(call("c6", "edit_file", MINE), "edited")]).unwrap();
        assert!(plan.ends_with(MINE), "{plan:?}");
    }

    #[test]
    fn the_newest_plan_wins_and_an_explicit_path_overrides_it() {
        let ws = tempfile::tempdir().unwrap();
        let dir = ws.path().join(PLANS_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(resolve_plan(ws.path(), None), None);

        // Written oldest-first, then stamped explicitly: relying on the clock
        // between two writes is exactly the flake this test would hide.
        let older = dir.join("older.md");
        let newer = dir.join("newer.md");
        std::fs::write(&older, "# older").unwrap();
        std::fs::write(&newer, "# newer").unwrap();
        let stamp = |path: &Path, secs: u64| {
            let file = std::fs::File::options().write(true).open(path).unwrap();
            let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
            file.set_times(std::fs::FileTimes::new().set_modified(when))
                .unwrap();
        };
        stamp(&newer, 1_700_000_000);
        stamp(&older, 1_600_000_000);
        assert_eq!(resolve_plan(ws.path(), None), Some(newer));
        assert_eq!(
            resolve_plan(ws.path(), Some(".oxen-harness/plans/older.md")),
            Some(older)
        );
        assert_eq!(resolve_plan(ws.path(), Some("missing.md")), None);
    }
}
