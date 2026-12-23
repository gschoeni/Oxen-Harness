//! DeepSeek tool rounds can continue the preceding computation when its
//! opaque reasoning is returned. It belongs to one turn and one model only.
//! Keep it off ChatMessage, which is persisted, displayed and shared.
use std::collections::HashMap;
use std::sync::Arc;

use crate::ChatMessage;

const MAX_BYTES: usize = 512 * 1024;

#[derive(Clone, Default)]
pub struct ToolContinuation {
    model: String,
    // Rebind positions after compression or compaction changes the prompt.
    calls: HashMap<String, (usize, Arc<str>)>,
}

impl std::fmt::Debug for ToolContinuation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolContinuation")
            .field("calls", &self.calls.len())
            .finish()
    }
}

impl ToolContinuation {
    pub fn for_model(model: &str) -> Self {
        if model == "deepseek-v4-1-flash"
            || model.eq_ignore_ascii_case("deepseek-ai/DeepSeek-V4.1-Flash")
        {
            Self {
                model: model.into(),
                ..Self::default()
            }
        } else {
            Self::default()
        }
    }

    /// One buffer per attempt. Drop oversized blocks whole, never replay a prefix.
    pub fn capture(&self, model: &str) -> Option<String> {
        (!self.model.is_empty() && self.model == model).then(String::new)
    }

    pub fn append(buffer: &mut Option<String>, delta: &str) {
        if let Some(text) = buffer {
            if text.len() + delta.len() <= MAX_BYTES {
                text.push_str(delta);
            } else {
                *buffer = None;
            }
        }
    }

    pub fn remember(&mut self, id: &str, text: String) {
        if !id.is_empty() && !text.is_empty() {
            self.calls.insert(id.to_owned(), (usize::MAX, text.into()));
        }
    }

    /// Use spare space only. One byte per free token is conservative even
    /// for non-English text. Prefer the most recent complete tool rounds.
    pub fn fit(&mut self, messages: &[ChatMessage], spare: usize) -> usize {
        if self.calls.is_empty() {
            return 0;
        }
        let mut previous = std::mem::take(&mut self.calls);
        let mut bytes = 0;
        for (index, message) in messages.iter().enumerate().rev() {
            if message.role == "user" || previous.is_empty() {
                break;
            }
            let Some(call) = message.tool_calls.as_ref().and_then(|calls| calls.first()) else {
                continue;
            };
            if let Some((id, (_, text))) = previous.remove_entry(&call.id) {
                if bytes + text.len() > spare.min(MAX_BYTES) {
                    break;
                }
                bytes += text.len();
                self.calls.insert(id, (index, text));
            }
        }
        bytes
    }

    pub(crate) fn for_message(&self, model: &str, index: usize, msg: &ChatMessage) -> Option<&str> {
        if self.model != model || msg.role != "assistant" {
            return None;
        }
        let call = msg.tool_calls.as_ref()?.first()?;
        let (position, text) = self.calls.get(&call.id)?;
        (*position == index).then_some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ChatRequest;
    use serde_json::json;

    const MODEL: &str = "deepseek-v4-1-flash";

    fn assistant(id: &str) -> ChatMessage {
        serde_json::from_value(json!({
            "role":"assistant",
            "tool_calls":[{"id":id, "function":{"name":"read_file", "arguments":"{}"}}]
        }))
        .unwrap()
    }

    #[test]
    fn only_the_matching_model_and_tool_round_receive_the_block() {
        let mut state = ToolContinuation::for_model(MODEL);
        assert!(ToolContinuation::for_model("other")
            .capture("other")
            .is_none());
        assert!(state.capture("fallback").is_none());
        let messages = vec![
            assistant("a"),
            ChatMessage::user("next"),
            assistant("a"),
            assistant("b"),
        ];
        state.remember("a", "first".into());
        state.remember("b", "second".into());
        assert_eq!(state.fit(&messages, 100), 11);
        let mut request = ChatRequest::new(MODEL, messages);
        request.continuation = state;
        let wire = request.to_body().unwrap();
        assert!(wire["messages"][0].get("reasoning_content").is_none());
        assert_eq!(wire["messages"][2]["reasoning_content"], "first");
        assert_eq!(wire["messages"][3]["reasoning_content"], "second");
        assert!(!format!("{request:?}").contains("second"));
        assert!(!serde_json::to_string(&request).unwrap().contains("second"));
        request.model = "fallback".into();
        assert!(!request.to_body().unwrap().to_string().contains("second"));
    }

    #[test]
    fn limited_space_drops_old_or_oversized_blocks_whole() {
        let mut state = ToolContinuation::for_model(MODEL);
        let messages = vec![assistant("a"), assistant("b")];
        state.remember("a", "earlier".into());
        state.remember("b", "later".into());
        assert_eq!(state.fit(&messages, 5), 5);
        assert_eq!(state.for_message(MODEL, 0, &messages[0]), None);
        assert_eq!(state.for_message(MODEL, 1, &messages[1]), Some("later"));
        assert_eq!(state.fit(&messages[1..], 10), 5);
        assert_eq!(state.for_message(MODEL, 0, &messages[1]), Some("later"));
        assert_eq!(state.fit(&messages, 4), 0);
        let mut block = state.capture(MODEL);
        ToolContinuation::append(&mut block, &"x".repeat(MAX_BYTES));
        ToolContinuation::append(&mut block, "x");
        assert!(block.is_none());
    }
}
