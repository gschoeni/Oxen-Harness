//! The agentic loop for oxen-harness.
//!
//! This crate sits above [`harness_llm`], [`harness_tools`], and
//! [`harness_store`] and wires them into the runtime loop:
//!
//! 1. Add the user's message to the transcript (and persist it).
//! 2. Call the model (streaming) with the available tool definitions.
//! 3. If the model requested tool calls, execute each tool, append the results
//!    as `tool` messages, and loop.
//! 4. Otherwise, return the assistant's final text.
//!
//! Every message (user, assistant, tool) is persisted verbatim to the history
//! store as it is produced.
//!
//! # Layout
//!
//! - [`Agent`] (in `agent/`) — construction, session lifecycle, and accessors;
//!   its `turn` child module holds the model/tool loop, and `compression` the
//!   outbound-request compression wiring.
//! - [`AgentConfig`] / [`RetryPolicy`] — per-agent configuration.
//! - [`AgentEvent`] — the stream of progress events a host renders live.
//! - [`AgentError`] — the crate error, wrapping the capability crates' errors.
//! - [`budget`] — token estimation and context-window budgeting.
//! - [`compact`] — pruning + summarization used when the transcript outgrows
//!   the window.
//! - [`fleet`] — run N subagents in parallel on detached side agents, with a
//!   concurrency cap and one multiplexed event stream.
//! - `prompt` — the default system prompt and the turn-corrective nudges
//!   (re-exported below).

mod agent;
mod config;
pub mod errlog;
mod error;
pub mod event;
mod interject;
mod prompt;
pub mod rules;
pub mod worktree;

pub mod ask_tool;
pub mod budget;
pub mod cache;
pub mod checkpoint;
pub mod compact;
pub mod fleet;
pub mod fleet_tool;
pub mod lane;
mod lane_lifecycle;
mod lane_profile;
pub mod lane_tools;
pub mod loopguard;
pub mod map_tool;
pub mod plan_mode;
pub mod throughput;
pub mod tree;

#[cfg(test)]
mod test_support;

pub use agent::advice::{memory_sensitive, MemoryAdvice, ReviewNote};
pub use agent::PlanVerdict;
pub use agent::{Agent, TurnStop};
pub use ask_tool::{AskModelTool, ASK_MODEL_TOOL};
pub use cache::PromptCacheMode;
pub use checkpoint::TurnCheckpoints;
pub use config::{
    AgentConfig, Endpoints, LocalStopReason, ModelEndpoint, ModelRoles, PriceBook, RetryPolicy,
    Role, RoleEfforts, RoundBudget, SessionBudget, StageModel, UsageTags,
};
pub use error::AgentError;
pub use event::AgentEvent;
pub use fleet_tool::{FleetSpawner, FleetTool, FLEET_TOOL};
pub use interject::Interjections;
pub use lane::{AgentTree, LaneStatus, LiveLaneInfo, SubagentResult};
pub use lane_lifecycle::WORKSPACE_STATE as LANE_WORKSPACE_STATE;
pub use lane_profile::LaneProfile;
pub use lane_tools::{ReadAgentTool, SendToAgentTool, READ_AGENT_TOOL, SEND_TO_AGENT_TOOL};
pub use map_tool::{MapAgentsTool, MAP_AGENTS_TOOL};
pub use prompt::subagent_appendix;
pub use prompt::{
    approved_plan_path, default_system_prompt, environment_section, plan_approved_prompt,
    system_prompt_with, system_prompt_with_env, OptionalTools, PLAN_MODE_ENTER, PLAN_MODE_EXIT,
};
pub use throughput::Throughput;
pub use tree::{TreeBudget, TreeLimits, TreeUsage};
