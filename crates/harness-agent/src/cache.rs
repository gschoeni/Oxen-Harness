//! Prompt-cache shaping and diagnostics.
//!
//! Two halves, both provider-neutral:
//!
//! - **Shaping** ([`PromptCacheMode`]) decides which outbound messages get
//!   Anthropic-style `cache_control` breakpoints (see
//!   [`harness_llm::ChatRequest::with_cache_anchors`]): the last two
//!   content-bearing user/assistant messages, so each tool-loop round extends
//!   the previous round's cached prefix — system prompt and tool definitions
//!   included — instead of re-billing it. Endpoints that don't support the
//!   marker ignore it; whether it *worked* is read from the usage a call
//!   reports, not assumed.
//!
//! - **Diagnostics** ([`fingerprints`] / [`diff_prefix`]) fingerprint each
//!   outbound message so a cache miss is attributable: a request that only
//!   appends to the previous one should hit the provider's prefix cache, and
//!   when one doesn't extend cleanly, the first changed index says what
//!   invalidated it (an edited message, a compaction splice, a tool change).

use std::hash::{Hash, Hasher};
use std::time::Duration;

use harness_llm::types::ChatMessage;

/// Session and model specific observations. Never shorten the configured
/// lifetime on a miss. Providers can evict entries for unrelated reasons.
#[derive(Debug, Default)]
pub(crate) struct CacheState {
    pub gap: Option<Duration>,
    pub rewrite: Option<&'static str>,
    prior_reminder: bool,
    pub operation: Option<&'static str>,
    observed: Duration,
}

impl CacheState {
    pub fn begin_request(
        &mut self,
        gap: Option<Duration>,
        tools_changed: bool,
        prefix: PrefixDiff,
        results_compressed: usize,
        reminder: bool,
    ) {
        let rewrite = self.rewrite.take();
        self.gap = gap;
        self.operation = if tools_changed {
            Some("tools")
        } else if rewrite.is_some() {
            rewrite
        } else if matches!(prefix, PrefixDiff::Diverged { .. }) {
            Some(if self.prior_reminder {
                "reminder"
            } else if results_compressed > 0 {
                "compression"
            } else {
                "messages"
            })
        } else {
            None
        };
        self.prior_reminder = reminder;
    }

    pub fn ttl(&self, base: Duration) -> Duration {
        base.max(self.observed)
    }

    pub fn observe(&mut self, base: Duration, full: usize, cached: usize) {
        let Some(gap) = self.gap else { return };
        if full < 4096 || base.is_zero() || gap < base {
            return;
        }
        if cached >= full - full / 5 {
            self.observed = self.observed.max(gap.min(base.saturating_mul(4)));
        } else if cached == 0 {
            self.observed = Duration::ZERO;
        }
    }
}

/// Whether (and when) outbound requests carry prompt-cache breakpoints.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PromptCacheMode {
    /// Never mark breakpoints.
    Off,
    /// Mark breakpoints only for model families known to honor
    /// Anthropic-style `cache_control` (Claude/Fable/Mythos names). The
    /// default: harmless where unsupported, a large input-cost discount where
    /// supported.
    #[default]
    Auto,
    /// Always mark breakpoints, whatever the model name.
    On,
}

impl PromptCacheMode {
    /// The message indices to anchor for a request to `model`: the last two
    /// content-bearing `user`/`assistant` messages, plus the tip when it is a
    /// tool result — or nothing when the mode/model opts out.
    ///
    /// Why this shape (each verified against hub.oxen.ai's Anthropic proxy):
    /// a breakpoint caches the *entire* prefix up to it — system prompt and
    /// tool definitions included — so markers belong near the tip, and
    /// anchoring the previous tip too keeps the provider's backward cache
    /// lookup anchored when a round appends several messages. Roles matter:
    /// a parts-form `system` message is rejected outright, a marker on a
    /// `tool` message is accepted but produces no caching, and an assistant
    /// message without content has nowhere to carry the marker — so those
    /// never get one of the two working anchors.
    ///
    /// The tip tool result gets a third marker anyway. Mid-turn, the newest
    /// messages are all tool calls and results, so the two working anchors
    /// stay on the turn's opening message while every round re-bills the
    /// growing loop (one session held 17K cached tokens for ~60 rounds while
    /// the prompt grew to ~200K). The proxy accepts the tool-role marker and
    /// ignores it today; once it maps the marker onto Anthropic's
    /// `tool_result` block the loop caches with no harness change. Three
    /// markers stay inside Anthropic's limit of four.
    pub fn anchors_for(&self, model: &str, messages: &[ChatMessage]) -> Vec<usize> {
        let enabled = match self {
            PromptCacheMode::Off => false,
            PromptCacheMode::On => true,
            PromptCacheMode::Auto => model_honors_cache_control(model),
        };
        if !enabled {
            return Vec::new();
        }
        let mut anchors: Vec<usize> = messages
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, m)| (m.role == "user" || m.role == "assistant") && m.content.is_some())
            .map(|(i, _)| i)
            .take(2)
            .collect();
        anchors.reverse();
        if let Some(tip) = messages.len().checked_sub(1) {
            if messages[tip].role == "tool" && messages[tip].content.is_some() {
                anchors.push(tip);
            }
        }
        anchors
    }
}

/// Model families that honor Anthropic-style `cache_control` markers (directly
/// or through the OpenAI-compatible proxies this harness targets).
fn model_honors_cache_control(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    ["claude", "fable", "mythos", "opus", "sonnet", "haiku"]
        .iter()
        .any(|family| m.contains(family))
}

/// A stable per-message fingerprint of the outbound transcript, for prefix
/// diffing between consecutive requests. Hash the fields directly: serializing
/// a second copy of every message (including inline images) just for
/// diagnostics is expensive. The comparison never leaves this process.
pub fn fingerprints(messages: &[ChatMessage]) -> Vec<u64> {
    messages
        .iter()
        .map(|m| {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            m.hash(&mut hasher);
            hasher.finish()
        })
        .collect()
}

/// One fingerprint over the whole tool-definition block (tool changes
/// invalidate the provider's cached prefix from the very top).
pub fn hash_tools(tools: &[serde_json::Value]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for tool in tools {
        tool.to_string().hash(&mut hasher);
    }
    hasher.finish()
}

/// How this request's message prefix relates to the previous request's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefixDiff {
    /// No previous request to compare against.
    First,
    /// The request extends the previous one unchanged — the shape a provider
    /// prefix cache rewards. `shared` is the reused message count.
    AppendOnly { shared: usize },
    /// A message inside the previously-sent prefix changed at `at` —
    /// everything from there on is a cache miss.
    Diverged { at: usize },
}

/// Classify `cur` against `prev` (see [`PrefixDiff`]). A shrunk transcript
/// (compaction splice) reports the divergence at the first changed index.
pub fn diff_prefix(prev: &[u64], cur: &[u64]) -> PrefixDiff {
    if prev.is_empty() {
        return PrefixDiff::First;
    }
    let shared = prev
        .iter()
        .zip(cur.iter())
        .take_while(|(a, b)| a == b)
        .count();
    if shared == prev.len() && cur.len() >= prev.len() {
        PrefixDiff::AppendOnly { shared }
    } else {
        PrefixDiff::Diverged { at: shared }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simultaneous_tool_change_consumes_the_pending_rewrite() {
        let mut state = CacheState {
            rewrite: Some("prune"),
            ..Default::default()
        };
        state.begin_request(None, true, PrefixDiff::First, 0, false);
        assert_eq!(state.operation, Some("tools"));
        state.begin_request(None, false, PrefixDiff::AppendOnly { shared: 1 }, 0, false);
        assert_eq!(state.operation, None);
    }

    #[test]
    fn cache_survival_is_learned_only_from_substantial_hits() {
        use std::time::Duration;
        let ttl = Duration::from_secs(300);
        let mut state = super::CacheState {
            gap: Some(Duration::from_secs(600)),
            ..Default::default()
        };
        state.observe(ttl, 20_000, 18_000);
        assert_eq!(state.ttl(ttl), Duration::from_secs(600));
        state.observe(ttl, 20_000, 0);
        assert_eq!(state.ttl(ttl), ttl);
        state.observe(ttl, 100, 100);
        assert_eq!(state.ttl(ttl), ttl);
    }

    #[test]
    fn auto_mode_anchors_only_cache_control_families() {
        let auto = PromptCacheMode::Auto;
        let msgs = vec![
            ChatMessage::system("s"),
            ChatMessage::user("u1"),
            ChatMessage::assistant("a1"),
            ChatMessage::user("u2"),
        ];
        // The last two content-bearing user/assistant messages carry the
        // markers — never the system prompt, which proxies reject in parts form.
        assert_eq!(auto.anchors_for("claude-fable-5", &msgs), vec![2, 3]);
        assert_eq!(
            auto.anchors_for("claude-opus-4-8", &msgs[..2]),
            vec![1],
            "a single eligible message gets the one anchor"
        );
        assert!(auto.anchors_for("gpt-5-mini", &msgs).is_empty());
        assert!(auto.anchors_for("qwen3-8b", &msgs).is_empty());
        assert!(auto.anchors_for("claude-fable-5", &[]).is_empty());
        assert!(
            auto.anchors_for("claude-fable-5", &msgs[..1]).is_empty(),
            "a system-only transcript has nothing to anchor"
        );

        assert_eq!(
            PromptCacheMode::On.anchors_for("gpt-5-mini", &msgs),
            vec![2, 3]
        );
        assert!(PromptCacheMode::Off
            .anchors_for("claude-fable-5", &msgs)
            .is_empty());
    }

    #[test]
    fn mid_turn_anchors_fall_back_to_user_and_assistant_plus_the_tip_tool_result() {
        // The realistic mid-turn shape: the newest messages are a pure tool
        // call and its result. A content-less assistant message has nowhere
        // to put a marker, and the proxy ignores tool-role markers today, so
        // the working anchors fall back to the latest content-bearing
        // user/assistant messages — and the tip tool result is marked too,
        // for when the proxy carries it through.
        let msgs = vec![
            ChatMessage::system("s"),
            ChatMessage::user("u1"),
            ChatMessage::assistant("working on it"),
            ChatMessage::assistant_with_tools(
                String::new(),
                vec![harness_llm::ToolCall {
                    id: "c1".into(),
                    kind: "function".into(),
                    function: harness_llm::FunctionCall {
                        name: "run_shell".into(),
                        arguments: "{}".into(),
                    },
                }],
            ),
            ChatMessage::tool_result("c1", "exit_code: 0"),
        ];
        assert_eq!(
            PromptCacheMode::Auto.anchors_for("claude-fable-5", &msgs),
            vec![1, 2, 4]
        );
        // Only the tip: an earlier tool result is never marked.
        let mut answered = msgs.clone();
        answered.push(ChatMessage::assistant("done"));
        assert_eq!(
            PromptCacheMode::Auto.anchors_for("claude-fable-5", &answered),
            vec![2, 5]
        );
    }

    #[test]
    fn fingerprints_distinguish_tool_arguments_ids_and_multimodal_parts() {
        use harness_llm::types::ContentPart;
        let call = |args: &str| {
            ChatMessage::assistant_with_tools(
                String::new(),
                vec![harness_llm::ToolCall {
                    id: "a".into(),
                    kind: "function".into(),
                    function: harness_llm::FunctionCall {
                        name: "inspect".into(),
                        arguments: args.into(),
                    },
                }],
            )
        };
        let messages = [
            call("{}"),
            call("{ \"n\": 2 }"),
            ChatMessage::tool_result("a", "same"),
            ChatMessage::tool_result("b", "same"),
            ChatMessage::user_parts(vec![ContentPart::image("first")]),
            ChatMessage::user_parts(vec![ContentPart::image("second")]),
            ChatMessage::user_parts(vec![ContentPart::file("a", "data")]),
            ChatMessage::user_parts(vec![ContentPart::file("b", "data")]),
        ];
        let hashes = fingerprints(&messages);
        assert_eq!(hashes, fingerprints(&messages));
        assert_eq!(
            hashes
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            messages.len()
        );
    }

    #[test]
    fn prefix_diff_classifies_append_edit_and_shrink() {
        let a = fingerprints(&[ChatMessage::system("s"), ChatMessage::user("u1")]);
        // Appending keeps the prefix.
        let b = fingerprints(&[
            ChatMessage::system("s"),
            ChatMessage::user("u1"),
            ChatMessage::assistant("a1"),
        ]);
        assert_eq!(diff_prefix(&a, &b), PrefixDiff::AppendOnly { shared: 2 });
        // Same transcript re-sent is still append-only (fully shared).
        assert_eq!(diff_prefix(&a, &a), PrefixDiff::AppendOnly { shared: 2 });

        // Editing an already-sent message diverges at its index.
        let edited = fingerprints(&[ChatMessage::system("s"), ChatMessage::user("EDITED")]);
        assert_eq!(diff_prefix(&a, &edited), PrefixDiff::Diverged { at: 1 });

        // A compaction splice (shorter, new content) diverges where it changed.
        let spliced = fingerprints(&[ChatMessage::system("s2")]);
        assert_eq!(diff_prefix(&a, &spliced), PrefixDiff::Diverged { at: 0 });

        // First request has nothing to compare against.
        assert_eq!(diff_prefix(&[], &a), PrefixDiff::First);
    }
}
