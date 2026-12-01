//! Spend limits and cost-routing preferences, shared by the CLI and desktop app.
//!
//! Persisted to `~/.oxen-harness/limits.json` (versioned, no secrets). Like
//! tool prefs, values are read when an agent is built, so a change takes
//! effect for new (and resumed) chats rather than the live one. A fresh
//! install enforces no limits and routes no models; the one default that acts
//! is side work asking reasoning models for `low` effort (see
//! [`ReasoningEfforts`]).

use harness_config::paths;
use serde::{Deserialize, Serialize};

use crate::RuntimeError;

/// Schema version for `limits.json`.
pub const SCHEMA_VERSION: u32 = 1;

/// Persisted limits. All optional: `None` means no limit / no override.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Limits {
    /// Hard per-session spend ceiling in tokens (prompt + completion). A
    /// session that would exceed it stops gracefully with its state saved.
    #[serde(default)]
    pub max_session_tokens: Option<usize>,
    /// The model compaction summaries run on (e.g. a cheap small model).
    /// `None` summarizes with the session model.
    #[serde(default)]
    pub summary_model: Option<String>,
    /// The model bulk mechanical work runs on: fleet lanes and review passes,
    /// which grep and read far more than they write. `None` uses the session
    /// model.
    #[serde(default)]
    pub smol_model: Option<String>,
    /// The model the codebase study game writes and grades questions on.
    /// `None` falls back to the smol model, then the session model.
    #[serde(default)]
    pub study_model: Option<String>,
    /// Models to try, in order, when the session model keeps failing
    /// transiently and its retries are spent. Empty means a failing provider
    /// ends the turn, which is the old behavior.
    #[serde(default)]
    pub fallback_models: Vec<String>,
    /// Tokens every subagent of one turn may spend together (the tree
    /// budget; see `harness_agent::TreeLimits`). `None` uses the default.
    #[serde(default)]
    pub max_tree_tokens: Option<usize>,
    /// Lane model calls in flight at once across a turn's whole tree of
    /// subagents (see `harness_agent::TreeLimits::max_parallel`). Lower it
    /// when the provider rate-limits a fleet. `None` uses the default.
    #[serde(default)]
    pub max_tree_parallel: Option<u32>,
    /// Whether a turn snapshots the workspace before its first edit, so a
    /// rewind can put the files back (see `harness_checkpoint`). `None` is
    /// on; set `false` for a workspace too large to snapshot comfortably.
    #[serde(default)]
    pub workspace_checkpoints: Option<bool>,
    /// How hard reasoning models think on side work (see
    /// [`ReasoningEfforts`]).
    #[serde(default)]
    pub reasoning_effort: ReasoningEfforts,
}

/// The `reasoning_effort` a request asks for, per kind of side work: a level
/// like `"low"`, or `null` to send none and leave the model's default.
/// Summaries and one-shot side tasks default to `"low"`, which costs a
/// fraction of the thinking tokens; subagents keep the session's default,
/// since a lane's reasoning is the work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReasoningEfforts {
    /// Compaction summaries that re-read the elided history from scratch.
    #[serde(default = "low_effort")]
    pub summaries: Option<String>,
    /// One-shot side tasks: study questions, theme generation.
    #[serde(default = "low_effort")]
    pub side_tasks: Option<String>,
    /// Fleet lanes, review passes and side agents.
    #[serde(default)]
    pub subagents: Option<String>,
}

fn low_effort() -> Option<String> {
    Some("low".to_string())
}

impl Default for ReasoningEfforts {
    fn default() -> Self {
        Self {
            summaries: low_effort(),
            side_tasks: low_effort(),
            subagents: None,
        }
    }
}

impl Limits {
    /// Whether turns take workspace checkpoints (on unless switched off).
    pub fn checkpoints_enabled(&self) -> bool {
        self.workspace_checkpoints.unwrap_or(true)
    }
}

/// Read the saved limits (defaults to no limits on a fresh install or an
/// unreadable file).
pub fn load() -> Limits {
    crate::config::load_or_default(paths::limits_file())
}

/// Atomically persist the limits and snapshot the config repo.
pub fn save(limits: &Limits) -> Result<(), RuntimeError> {
    crate::config::write_and_snapshot(
        &paths::limits_file()?,
        SCHEMA_VERSION,
        limits,
        "Update spend limits",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::with_temp_home;

    #[test]
    fn defaults_enforce_nothing_and_round_trip() {
        with_temp_home(|| {
            let fresh = load();
            assert!(fresh.max_session_tokens.is_none());
            assert!(fresh.summary_model.is_none());
            assert!(fresh.smol_model.is_none());
            assert!(fresh.fallback_models.is_empty());

            save(&Limits {
                max_session_tokens: Some(2_000_000),
                summary_model: Some("gemini-2-5-flash".into()),
                smol_model: Some("claude-haiku-4-5".into()),
                study_model: Some("deepseek-v4-1-flash".into()),
                fallback_models: vec!["claude-sonnet-5".into()],
                max_tree_tokens: Some(500_000),
                max_tree_parallel: Some(2),
                workspace_checkpoints: Some(false),
                reasoning_effort: ReasoningEfforts {
                    summaries: None,
                    side_tasks: Some("minimal".into()),
                    subagents: Some("medium".into()),
                },
            })
            .unwrap();
            let loaded = load();
            assert!(fresh.checkpoints_enabled());
            assert!(!loaded.checkpoints_enabled());
            assert_eq!(loaded.max_session_tokens, Some(2_000_000));
            assert_eq!(loaded.summary_model.as_deref(), Some("gemini-2-5-flash"));
            assert_eq!(loaded.smol_model.as_deref(), Some("claude-haiku-4-5"));
            assert_eq!(loaded.study_model.as_deref(), Some("deepseek-v4-1-flash"));
            assert_eq!(loaded.fallback_models, vec!["claude-sonnet-5".to_string()]);
            assert_eq!(loaded.reasoning_effort.summaries, None, "null sends none");
            assert_eq!(
                loaded.reasoning_effort.side_tasks.as_deref(),
                Some("minimal")
            );
            assert_eq!(loaded.reasoning_effort.subagents.as_deref(), Some("medium"));
        });
    }

    #[test]
    fn side_work_thinks_lightly_unless_told_otherwise() {
        // A fresh install, and a file from before the setting existed.
        assert_eq!(
            Limits::default().reasoning_effort,
            ReasoningEfforts::default()
        );
        let old: Limits = serde_json::from_str(r#"{"summary_model":"m"}"#).unwrap();
        assert_eq!(old.reasoning_effort.summaries.as_deref(), Some("low"));
        assert_eq!(old.reasoning_effort.side_tasks.as_deref(), Some("low"));
        assert_eq!(old.reasoning_effort.subagents, None);
        // Naming one role leaves the others at their defaults.
        let partial: Limits =
            serde_json::from_str(r#"{"reasoning_effort":{"subagents":"low"}}"#).unwrap();
        assert_eq!(partial.reasoning_effort.summaries.as_deref(), Some("low"));
        assert_eq!(partial.reasoning_effort.subagents.as_deref(), Some("low"));
        // `null` opts a role out.
        let off: Limits =
            serde_json::from_str(r#"{"reasoning_effort":{"summaries":null}}"#).unwrap();
        assert_eq!(off.reasoning_effort.summaries, None);
    }
}
