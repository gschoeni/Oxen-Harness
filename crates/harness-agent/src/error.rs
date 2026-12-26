//! The error type for the agent loop.

use harness_llm::{AttachmentError, LlmError};
use harness_store::HistoryError;
use harness_tools::ToolError;

/// Errors that can arise while running the agent loop.
///
/// Capability-crate errors ([`LlmError`], [`ToolError`], [`HistoryError`]) flow
/// up transparently via `#[from]`, so hosts can still match on them — e.g. the
/// CLI's auth handling matches `AgentError::Llm(LlmError::Api { status: 401, .. })`.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error(transparent)]
    Llm(#[from] LlmError),
    #[error(transparent)]
    Tool(#[from] ToolError),
    #[error(transparent)]
    History(#[from] HistoryError),
    #[error("attachment IO failed: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Attachment(#[from] AttachmentError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("workspace checkpoint: {0}")]
    Checkpoint(#[from] harness_checkpoint::CheckpointError),
    #[error("attachments total {size} bytes, over the {max}-byte per-turn limit")]
    AttachmentsTooLarge { size: usize, max: usize },
    #[error(
        "the subagent ran past its {}s time limit and did not stop when asked",
        after.as_secs()
    )]
    TimedOut { after: std::time::Duration },
    #[error(
        "the conversation grew past the model's context window \
         (~{used} prompt tokens, limit ~{window}); start a fresh session, \
         or switch to a model with a larger context window"
    )]
    ContextWindowExceeded { used: usize, window: usize },
    #[error(
        "the model endpoint failed {attempts} times in a row \
         ({model} at {endpoint}) — last error: {source}"
    )]
    RetriesExhausted {
        attempts: u32,
        model: String,
        endpoint: String,
        source: Box<LlmError>,
    },
    /// A local model's server has exited (the memory guard stopped it, or it
    /// crashed), so its port refuses connections. Retrying cannot help, so
    /// this fails at once instead of spending the backoff on a closed port.
    #[error("{}]", local_gone_message(model, reason.as_deref()))]
    LocalServerGone {
        model: String,
        endpoint: String,
        /// The memory guard's stop reason, when it was what stopped it.
        reason: Option<String>,
        source: Box<LlmError>,
    },
    /// A model other than the session's was asked for, and the host says it
    /// can't be reached right now (a local model that isn't loaded, an
    /// endpoint with no credentials). Sending the call to the session's
    /// endpoint instead would reach the wrong server under a name it has
    /// never heard of.
    #[error("{model} can't be reached: {reason}")]
    ModelUnavailable { model: String, reason: String },
    #[error("{model} stopped the response due to a content filter (content_filter)")]
    ContentFiltered { model: String },
    #[error("{}", empty_reply_message(model, *attempts, *output_cap))]
    EmptyReply {
        attempts: u32,
        model: String,
        /// The request's `max_tokens`, when the empty replies spent all of it
        /// — the reply was cut off rather than never written.
        output_cap: Option<usize>,
    },
}

fn empty_reply_message(model: &str, attempts: u32, output_cap: Option<usize>) -> String {
    match output_cap {
        Some(cap) => format!(
            "{model} hit its {cap}-token output limit {attempts} times in a row before any \
             text or tool call arrived. Ask for the work in smaller pieces or switch models."
        ),
        None => format!(
            "{model} returned an empty reply {attempts} times in a row (no text, no tool call). \
             Try a shorter request or switch models."
        ),
    }
}

fn local_gone_message(model: &str, reason: Option<&str>) -> String {
    match reason {
        Some(why) => {
            format!("{model}'s local server was stopped, so the turn could not finish: {why}")
        }
        None => format!(
            "{model}'s local server is no longer running, so the turn could not finish \
             (it exited or was stopped while the request was in flight)"
        ),
    }
}

impl AgentError {
    /// The model-endpoint failure behind this error, whether it surfaced
    /// directly or as the last of an exhausted retry run — so a host or log
    /// can reach the status and raw provider body without matching both
    /// variants.
    pub fn llm(&self) -> Option<&LlmError> {
        match self {
            AgentError::Llm(e) => Some(e),
            AgentError::RetriesExhausted { source, .. } => Some(source),
            AgentError::LocalServerGone { source, .. } => Some(source),
            _ => None,
        }
    }
}
