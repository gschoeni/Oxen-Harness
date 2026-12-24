//! Streaming (SSE) decoding and chunk assembly.
//!
//! Oxen.ai streams `chat.completion.chunk` objects as server-sent events:
//! each event is a `data: {json}` line, terminated by `data: [DONE]`. This
//! module decodes that byte stream into payloads ([`SseDecoder`]) and
//! reassembles the deltas back into a single message ([`StreamAssembler`]),
//! including merging streamed tool-call fragments by index.

use std::collections::BTreeMap;

use crate::types::{
    ChatChunk, ChatMessage, FunctionCall, Reasoning, ReasoningField, ToolCall, Usage,
};

/// An event surfaced to a streaming consumer (e.g. the REPL) as it arrives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    /// An incremental piece of assistant text.
    Token(String),
    /// An incremental piece of a thinking model's reasoning. Never part of
    /// the assembled reply; surfaced so callers can see the model working
    /// (and count what it generates) while no visible text streams.
    Reasoning(String),
    /// The model began emitting a tool call — surfaced as soon as the tool's
    /// name is known, before its (possibly long) arguments finish streaming, so
    /// the UI can react while a tool like `canvas` is still being written.
    ToolCallStart { index: u64, name: String },
    /// An incremental piece of a tool call's arguments (the raw JSON fragment),
    /// tagged with the tool's name so a UI can stream the in-progress content —
    /// e.g. a file being written or a canvas document being authored.
    /// `index` tells parallel calls apart: their fragments can interleave.
    ToolCallDelta {
        index: u64,
        name: String,
        arguments: String,
    },
    /// The stream finished, with the model's finish reason if provided.
    Done { finish_reason: Option<String> },
}

/// The message reassembled from a full stream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AssembledMessage {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: Option<String>,
    /// Whether any reasoning streamed: a diagnostic that is safe to log, unlike
    /// the text itself.
    pub saw_reasoning: bool,
    /// Real token usage from the endpoint, if it sent a usage chunk. `None`
    /// means the caller should fall back to a client-side estimate.
    pub usage: Option<Usage>,
    /// The service tier the endpoint reported serving the call on, if it
    /// reported one (see [`crate::types::ChatChunk::service_tier`]).
    pub service_tier: Option<String>,
    /// The model refused the request's `reasoning_effort`, so the reply came
    /// from a resend without one (see `OxenClient::stream_chat`).
    pub reasoning_effort_dropped: bool,
    /// The reasoning behind the reply, for its author's later calls.
    pub reasoning: Option<Reasoning>,
    /// Characters of earlier reasoning in the request that got this reply,
    /// which a refusal or a fallback model can make differ from what was asked.
    pub replayed_reasoning_chars: usize,
}

impl AssembledMessage {
    pub fn wants_tools(&self) -> bool {
        !self.tool_calls.is_empty()
    }

    pub fn to_message(&self) -> ChatMessage {
        ChatMessage {
            reasoning: self.reasoning.clone(),
            ..ChatMessage::assistant_with_tools(self.content.clone(), self.tool_calls.clone())
        }
    }
}

/// Incremental decoder turning raw SSE bytes into `data:` payload strings.
#[derive(Debug, Default)]
pub struct SseDecoder {
    // Bytes, not a `String`: a chunk boundary can fall inside a multi-byte
    // character, so only complete lines are decoded. `\n` never occurs inside
    // a UTF-8 sequence, which makes it a safe place to split.
    buf: Vec<u8>,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a chunk of bytes; return any complete `data:` payloads found.
    ///
    /// Lines that are not `data:` lines (comments, `event:` lines, blanks) are
    /// ignored. The `data: ` prefix is stripped from returned payloads.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(bytes);
        let mut payloads = Vec::new();

        while let Some(newline) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=newline).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\r', '\n']);
            if let Some(rest) = line.strip_prefix("data:") {
                payloads.push(rest.trim().to_string());
            }
        }
        payloads
    }
}

/// Reassembles streamed chunks into a single [`AssembledMessage`].
#[derive(Debug, Default)]
pub struct StreamAssembler {
    content: String,
    finish_reason: Option<String>,
    tool_fragments: BTreeMap<u64, ToolFragment>,
    usage: Option<Usage>,
    service_tier: Option<String>,
    done: bool,
    failure: Option<StreamFailure>,
    saw_reasoning: bool,
    malformed: bool,
    /// The model whose reasoning is kept for its later calls. Without one, the
    /// reasoning is surfaced as it streams and not held.
    author: Option<String>,
    reasoning: Option<(ReasoningField, String)>,
}

/// A failure the server reported inside the stream — an `{"error": …}` frame,
/// sent because the `200` was already on the wire when the provider failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamFailure {
    /// The HTTP status the frame carried (`error.code`), or 502 when it
    /// carried none: the reply failed upstream of us either way.
    pub status: u16,
    /// The raw frame, in the same shape as an error response body.
    pub body: String,
}

impl StreamFailure {
    /// Read a payload as an error frame, if it is one.
    fn parse(payload: &str) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_str(payload).ok()?;
        let error = value.get("error").filter(|e| !e.is_null())?;
        let status = error
            .get("code")
            .and_then(serde_json::Value::as_u64)
            .and_then(|code| u16::try_from(code).ok())
            .filter(|code| (400..=599).contains(code))
            .unwrap_or(502);
        Some(Self {
            status,
            body: payload.to_string(),
        })
    }
}

#[derive(Debug, Default)]
struct ToolFragment {
    id: String,
    name: String,
    arguments: String,
}

/// The outcome of merging one tool-call delta: the fragment's current name, the
/// name iff this delta first named it, and any arguments fragment it carried.
struct MergedDelta {
    index: u64,
    name: String,
    started: Option<String>,
    arguments: Option<String>,
}

impl StreamAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn by(author: String) -> Self {
        Self {
            // A turn-local model's reasoning must never reach a message.
            author: (!crate::ToolContinuation::handles(&author)).then_some(author),
            ..Self::default()
        }
    }

    pub fn is_done(&self) -> bool {
        self.done
    }

    /// Whether the stream reached a proper end: the `[DONE]` sentinel arrived,
    /// or a chunk carried a finish reason (some servers omit the sentinel).
    /// A stream that ends with neither was cut off mid-reply.
    pub fn is_complete(&self) -> bool {
        self.done || self.finish_reason.is_some()
    }

    /// The failure the server reported mid-stream, if any. It outranks
    /// [`Self::is_complete`]: the `[DONE]` after an error frame only closes
    /// the stream.
    pub fn failure(&self) -> Option<&StreamFailure> {
        self.failure.as_ref()
    }

    /// Process one decoded `data:` payload, returning the events it surfaces.
    ///
    /// A single chunk can yield more than one event — e.g. the chunk that first
    /// names a tool may also carry the opening of its arguments, surfacing both
    /// a [`StreamEvent::ToolCallStart`] and a [`StreamEvent::ToolCallDelta`].
    /// Returns an empty vec for payloads that carry no surfaced event.
    pub fn accept(&mut self, payload: &str) -> Vec<StreamEvent> {
        // Local endpoints can use empty data lines as keep-alives.
        if payload.is_empty() {
            return Vec::new();
        }
        if payload == "[DONE]" {
            self.done = true;
            return vec![StreamEvent::Done {
                finish_reason: self.finish_reason.clone(),
            }];
        }

        // Checked before the chunk parse: every chunk field is optional, so an
        // error frame would otherwise decode as an empty chunk and vanish.
        if self.failure.is_none() && payload.contains("\"error\"") {
            self.failure = StreamFailure::parse(payload);
            if self.failure.is_some() {
                return Vec::new();
            }
        }

        let chunk: ChatChunk = match serde_json::from_str(payload) {
            Ok(c) => c,
            Err(_) => {
                // A malformed delta may have contained part of a tool call.
                // Keep reading for an explicit error, but never run the fragment.
                self.malformed = true;
                return Vec::new();
            }
        };

        // The usage chunk usually arrives last and carries no choices; capture
        // it whenever present so `finish` can report real token counts.
        if let Some(usage) = chunk.usage {
            self.usage = Some(usage);
        }
        if let Some(tier) = chunk.service_tier {
            self.service_tier = Some(tier);
        }

        let mut events = Vec::new();
        for choice in chunk.choices {
            if let Some(reason) = choice.finish_reason {
                self.finish_reason = Some(reason);
            }
            let reasoning = match choice.delta.reasoning_content {
                Some(text) => Some((ReasoningField::ReasoningContent, text)),
                None => (choice.delta.reasoning).map(|text| (ReasoningField::Reasoning, text)),
            };
            if let Some((field, text)) = reasoning.filter(|(_, text)| !text.is_empty()) {
                self.saw_reasoning = true;
                if self.author.is_some() {
                    let (_, whole) = self.reasoning.get_or_insert((field, String::new()));
                    whole.push_str(&text);
                }
                events.push(StreamEvent::Reasoning(text));
            }
            if let Some(text) = choice.delta.content {
                if !text.is_empty() {
                    self.content.push_str(&text);
                    events.push(StreamEvent::Token(text));
                }
            }
            if let Some(tool_deltas) = choice.delta.tool_calls {
                for delta in tool_deltas {
                    let merged = self.merge_tool_delta(&delta);
                    // Surface the tool name the first time we see it, so a long
                    // tool call (e.g. a canvas document) signals its start early.
                    if let Some(name) = merged.started {
                        events.push(StreamEvent::ToolCallStart {
                            index: merged.index,
                            name,
                        });
                    }
                    // Surface each arguments fragment so a UI can stream the
                    // in-progress content (a file being written, a canvas doc).
                    if let Some(arguments) = merged.arguments {
                        events.push(StreamEvent::ToolCallDelta {
                            index: merged.index,
                            name: merged.name,
                            arguments,
                        });
                    }
                }
            }
        }
        events
    }

    /// Merge a tool-call delta into its fragment, reporting whether this delta
    /// first named the tool and any arguments fragment it carried.
    fn merge_tool_delta(&mut self, delta: &serde_json::Value) -> MergedDelta {
        let index = delta.get("index").and_then(|v| v.as_u64()).unwrap_or(0);
        let frag = self.tool_fragments.entry(index).or_default();
        if let Some(id) = delta.get("id").and_then(|v| v.as_str()) {
            frag.id = id.to_string();
        }
        let mut started = None;
        let mut arguments = None;
        if let Some(func) = delta.get("function") {
            if let Some(name) = func.get("name").and_then(|v| v.as_str()) {
                let was_unnamed = frag.name.is_empty();
                frag.name.push_str(name);
                if was_unnamed && !frag.name.is_empty() {
                    started = Some(frag.name.clone());
                }
            }
            // Arguments arrive as a JSON string fragment; some models (via
            // some gateways) send the whole object as a JSON value instead.
            // Dropping the latter left a canvas call with no arguments after
            // a 40-second generation, and the re-sent empty call drew a 400.
            let args = match func.get("arguments") {
                Some(serde_json::Value::String(s)) => Some(s.clone()),
                Some(serde_json::Value::Null) | None => None,
                Some(value) => Some(value.to_string()),
            };
            if let Some(args) = args.filter(|a| !a.is_empty()) {
                frag.arguments.push_str(&args);
                arguments = Some(args);
            }
        }
        MergedDelta {
            index,
            name: frag.name.clone(),
            started,
            arguments,
        }
    }

    pub(crate) fn malformed(&self) -> bool {
        self.malformed
    }

    /// Finalize the stream into the assembled message.
    pub fn finish(self) -> AssembledMessage {
        let tool_calls = self
            .tool_fragments
            .into_values()
            .map(|f| ToolCall {
                id: f.id,
                kind: "function".to_string(),
                function: FunctionCall {
                    name: f.name,
                    arguments: f.arguments,
                },
            })
            .collect();
        let reasoning = self
            .author
            .zip(self.reasoning)
            .map(|(author, (field, text))| Reasoning {
                author,
                field,
                text,
            });
        AssembledMessage {
            content: self.content,
            tool_calls,
            finish_reason: self.finish_reason,
            saw_reasoning: self.saw_reasoning,
            usage: self.usage,
            service_tier: self.service_tier,
            reasoning_effort_dropped: false,
            reasoning,
            replayed_reasoning_chars: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_frame_is_kept_as_the_stream_failure() {
        let mut asm = StreamAssembler::new();
        asm.accept(r#"{"choices":[{"index":0,"delta":{"content":"partial"}}]}"#);
        let frame = r#"{"error":{"type":"model_response_error","detail":":timeout","code":504}}"#;
        assert!(asm.accept(frame).is_empty());
        asm.accept("[DONE]");

        let failure = asm.failure().expect("the error frame is a failure");
        assert_eq!(failure.status, 504);
        assert_eq!(failure.body, frame);
    }

    #[test]
    fn an_error_frame_without_a_status_reads_as_a_bad_gateway() {
        let mut asm = StreamAssembler::new();
        asm.accept(r#"{"error":{"message":"overloaded","code":"overloaded_error"}}"#);
        assert_eq!(asm.failure().map(|f| f.status), Some(502));
    }

    #[test]
    fn reply_text_that_mentions_an_error_is_not_a_failure() {
        let mut asm = StreamAssembler::new();
        let events = asm.accept(
            r#"{"choices":[{"index":0,"delta":{"content":"the \"error\" key"}}],"error":null}"#,
        );
        assert_eq!(events.len(), 1);
        assert!(asm.failure().is_none());
    }

    #[test]
    fn decoder_extracts_data_payloads_across_boundaries() {
        let mut dec = SseDecoder::new();
        assert!(dec.push(b"data: hel").is_empty());
        let out = dec.push(b"lo\n\ndata: [DONE]\n");
        assert_eq!(out, vec!["hello".to_string(), "[DONE]".to_string()]);
    }

    #[test]
    fn decoder_keeps_a_character_split_across_chunks() {
        // The network splits bytes, not characters: "é" is two bytes, and a
        // chunk boundary between them must not turn it into U+FFFD.
        let line = "data: café 🐂\n".as_bytes();
        let split = line.iter().position(|&b| b == 0xC3).unwrap() + 1;
        let mut dec = SseDecoder::new();
        assert!(dec.push(&line[..split]).is_empty());
        assert_eq!(dec.push(&line[split..]), vec!["café 🐂".to_string()]);
    }

    #[test]
    fn assembles_streamed_content_tokens() {
        let mut asm = StreamAssembler::new();
        let chunk = |c: &str| {
            format!(
                r#"{{"choices":[{{"index":0,"delta":{{"content":"{c}"}},"finish_reason":null}}]}}"#
            )
        };
        assert_eq!(
            asm.accept(&chunk("Hello ")),
            vec![StreamEvent::Token("Hello ".into())]
        );
        assert_eq!(
            asm.accept(&chunk("ox")),
            vec![StreamEvent::Token("ox".into())]
        );
        let done = asm.accept("[DONE]");
        assert!(matches!(done.as_slice(), [StreamEvent::Done { .. }]));
        let msg = asm.finish();
        assert_eq!(msg.content, "Hello ox");
        assert!(!msg.wants_tools());
    }

    #[test]
    fn merges_streamed_tool_call_fragments_by_index() {
        let mut asm = StreamAssembler::new();
        asm.accept(
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"read_file","arguments":"{\"pa"}}]}}]}"#,
        );
        asm.accept(
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"a.rs\"}"}}]}}]}"#,
        );
        asm.accept(r#"{"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#);
        let msg = asm.finish();
        assert!(msg.wants_tools());
        assert_eq!(msg.tool_calls.len(), 1);
        assert_eq!(msg.tool_calls[0].id, "call_1");
        assert_eq!(msg.tool_calls[0].function.name, "read_file");
        let args = msg.tool_calls[0].function.parsed_arguments().unwrap();
        assert_eq!(args["path"], "a.rs");
    }

    #[test]
    fn arguments_sent_as_a_json_object_are_kept() {
        let mut asm = StreamAssembler::new();
        asm.accept(
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"canvas","arguments":{"format":"markdown","title":"Report"}}}]}}]}"#,
        );
        asm.accept(r#"{"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#);
        let msg = asm.finish();
        let args = msg.tool_calls[0].function.parsed_arguments().unwrap();
        assert_eq!(args["format"], "markdown");
        assert_eq!(args["title"], "Report");
        assert_eq!(msg.finish_reason.as_deref(), Some("tool_calls"));
    }

    #[test]
    fn merges_multiple_parallel_tool_calls_by_distinct_index() {
        // The model can request several tools in one response; each streams under
        // its own `index`, interleaved. They must reassemble into separate calls,
        // in index order, without their arguments bleeding together.
        let mut asm = StreamAssembler::new();
        asm.accept(
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_a","function":{"name":"read_file","arguments":"{\"path\":"}}]}}]}"#,
        );
        asm.accept(
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"id":"call_b","function":{"name":"search_files","arguments":"{\"pattern\":"}}]}}]}"#,
        );
        asm.accept(
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.rs\"}"}}]}}]}"#,
        );
        asm.accept(
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"function":{"arguments":"\"fn\"}"}}]}}]}"#,
        );
        let msg = asm.finish();
        assert_eq!(msg.tool_calls.len(), 2);
        assert_eq!(msg.tool_calls[0].id, "call_a");
        assert_eq!(msg.tool_calls[0].function.name, "read_file");
        assert_eq!(
            msg.tool_calls[0].function.parsed_arguments().unwrap()["path"],
            "a.rs"
        );
        assert_eq!(msg.tool_calls[1].id, "call_b");
        assert_eq!(msg.tool_calls[1].function.name, "search_files");
        assert_eq!(
            msg.tool_calls[1].function.parsed_arguments().unwrap()["pattern"],
            "fn"
        );
    }

    #[test]
    fn captures_usage_from_final_chunk() {
        let mut asm = StreamAssembler::new();
        asm.accept(r#"{"choices":[{"index":0,"delta":{"content":"hi"}}]}"#);
        // The trailing usage chunk carries no choices.
        asm.accept(
            r#"{"choices":[],"usage":{"prompt_tokens":1234,"completion_tokens":56,"total_tokens":1290}}"#,
        );
        let msg = asm.finish();
        assert_eq!(msg.content, "hi");
        let usage = msg.usage.expect("usage captured");
        assert_eq!(usage.prompt_tokens, 1234);
        assert_eq!(usage.completion_tokens, 56);
    }

    #[test]
    fn surfaces_reasoning_deltas_without_folding_them_into_the_reply() {
        // llama-server (`reasoning_content`) and OpenRouter-style hubs
        // (`reasoning`) stream a thinking model's reasoning beside the reply.
        // It is generated output — a speed meter must see it — but never
        // part of the assistant message.
        let mut asm = StreamAssembler::new();
        let a =
            asm.accept(r#"{"choices":[{"index":0,"delta":{"reasoning_content":"let me think"}}]}"#);
        let b = asm.accept(r#"{"choices":[{"index":0,"delta":{"reasoning":" more"}}]}"#);
        asm.accept(r#"{"choices":[{"index":0,"delta":{"content":"hi"}}]}"#);
        assert_eq!(a, vec![StreamEvent::Reasoning("let me think".into())]);
        assert_eq!(b, vec![StreamEvent::Reasoning(" more".into())]);
        assert_eq!(asm.finish().content, "hi");
    }

    #[test]
    fn a_reply_keeps_its_reasoning_under_the_name_the_server_gave_it() {
        for (name, field) in [
            ("reasoning_content", ReasoningField::ReasoningContent),
            ("reasoning", ReasoningField::Reasoning),
        ] {
            let mut asm = StreamAssembler::by("deepseek-v4".into());
            for piece in ["let me", " think"] {
                let chunk = serde_json::json!({"choices": [{"index": 0, "delta": {name: piece}}]});
                asm.accept(&chunk.to_string());
            }
            asm.accept(r#"{"choices":[{"index":0,"delta":{"content":"hi"}}]}"#);

            let message = asm.finish().to_message();
            assert_eq!(message.content_text().as_deref(), Some("hi"));
            assert_eq!(
                message.reasoning,
                Some(Reasoning {
                    author: "deepseek-v4".into(),
                    field,
                    text: "let me think".into(),
                })
            );
        }
    }

    #[test]
    fn a_turn_local_models_reasoning_streams_but_never_enters_the_reply() {
        let mut asm = StreamAssembler::by("deepseek-v4-1-flash".into());
        let events =
            asm.accept(r#"{"choices":[{"index":0,"delta":{"reasoning_content":"private"}}]}"#);
        assert_eq!(events, [StreamEvent::Reasoning("private".into())]);
        let reply = asm.finish();
        assert!(reply.saw_reasoning);
        assert_eq!(reply.to_message().reasoning, None);
        assert!(!format!("{reply:?}").contains("private"));
    }

    #[test]
    fn captures_the_service_tier_the_endpoint_reports() {
        let mut asm = StreamAssembler::new();
        asm.accept(
            r#"{"choices":[{"index":0,"delta":{"content":"hi"}}],"service_tier":"default"}"#,
        );
        asm.accept(r#"{"choices":[],"usage":{"prompt_tokens":1},"service_tier":"priority"}"#);
        assert_eq!(asm.finish().service_tier.as_deref(), Some("priority"));

        let mut silent = StreamAssembler::new();
        silent.accept(r#"{"choices":[{"index":0,"delta":{"content":"hi"}}]}"#);
        assert_eq!(silent.finish().service_tier, None);
    }

    #[test]
    fn usage_absent_when_endpoint_sends_none() {
        let mut asm = StreamAssembler::new();
        asm.accept(r#"{"choices":[{"index":0,"delta":{"content":"hi"}}]}"#);
        assert!(asm.finish().usage.is_none());
    }

    #[test]
    fn surfaces_tool_name_and_argument_deltas_while_streaming() {
        let mut asm = StreamAssembler::new();
        // First chunk names the tool and opens its arguments.
        let first = asm.accept(
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"write_file","arguments":"{\"pa"}}]}}]}"#,
        );
        assert_eq!(
            first,
            vec![
                StreamEvent::ToolCallStart {
                    index: 0,
                    name: "write_file".into()
                },
                StreamEvent::ToolCallDelta {
                    index: 0,
                    name: "write_file".into(),
                    arguments: "{\"pa".into()
                },
            ]
        );
        // Subsequent chunks carry only argument fragments, tagged with the name.
        let second = asm.accept(
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"a.rs\"}"}}]}}]}"#,
        );
        assert_eq!(
            second,
            vec![StreamEvent::ToolCallDelta {
                index: 0,
                name: "write_file".into(),
                arguments: "th\":\"a.rs\"}".into()
            }]
        );
    }
}
