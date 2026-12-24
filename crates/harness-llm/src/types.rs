//! OpenAI-compatible chat completion wire types for the Oxen.ai API.
//!
//! These mirror the request/response shapes documented at
//! <https://docs.oxen.ai/examples/inference/chat_completions>, including tool
//! calling and the streaming `chat.completion.chunk` deltas.

use serde::{Deserialize, Serialize};

/// The body of a chat message: either plain text or an ordered list of content
/// parts (text interleaved with images/files).
///
/// Serializing text-only messages as a bare JSON string keeps the wire format
/// byte-identical to before multimodal support; only messages that actually
/// carry attachments serialize as the OpenAI-style content-part array.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(untagged)]
pub enum MessageContent {
    Text(String),
    Parts(Vec<ContentPart>),
}

impl MessageContent {
    /// The plain text of this content: the string for `Text`, or the
    /// concatenation of any text parts for `Parts` (attachments contribute no
    /// text). Used for display, budgeting, and persistence-derived previews.
    pub fn as_text(&self) -> String {
        match self {
            MessageContent::Text(s) => s.clone(),
            MessageContent::Parts(parts) => parts
                .iter()
                .filter_map(|p| match p {
                    ContentPart::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(""),
        }
    }

    /// Approximate character weight for token budgeting. Text contributes its
    /// length; image/file parts add a flat nominal cost, since the model charges
    /// attachments by image tiles, not by their (huge) data-URI length.
    ///
    /// The weights are deliberately conservative (high): a model charges a
    /// full-resolution image at well over a thousand tokens, so the old flat
    /// ~256-token estimate let a single screenshot silently blow the window.
    /// We can't know the exact tile count without decoding, so we over-budget a
    /// little rather than under-budget into an overflow. Values are in
    /// character-equivalents (callers divide by ~4 chars/token).
    pub fn budget_len(&self) -> usize {
        // ~1,600 tokens — an image at full tile cost.
        const IMAGE_CHARS: usize = 6_400;
        // ~3,000 tokens — a document (e.g. a multi-page PDF) costs more than one
        // image; conservative since real page counts vary widely.
        const FILE_CHARS: usize = 12_000;
        match self {
            MessageContent::Text(s) => s.len(),
            MessageContent::Parts(parts) => parts
                .iter()
                .map(|p| match p {
                    ContentPart::Text { text } => text.len(),
                    ContentPart::ImageUrl { .. } => IMAGE_CHARS,
                    ContentPart::File { .. } => FILE_CHARS,
                })
                .sum(),
        }
    }

    /// True if this is text-only (no image/file parts).
    pub fn is_text_only(&self) -> bool {
        match self {
            MessageContent::Text(_) => true,
            MessageContent::Parts(parts) => {
                parts.iter().all(|p| matches!(p, ContentPart::Text { .. }))
            }
        }
    }
}

impl From<String> for MessageContent {
    fn from(s: String) -> Self {
        MessageContent::Text(s)
    }
}

impl From<&str> for MessageContent {
    fn from(s: &str) -> Self {
        MessageContent::Text(s.to_string())
    }
}

/// One part of a multimodal message body (OpenAI-compatible content parts).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    /// A run of text.
    Text { text: String },
    /// An image, carried as a URL or `data:` URI.
    ImageUrl { image_url: ImageUrl },
    /// A document (e.g. a PDF), carried as a `data:` URI under `file_data`.
    File { file: FileData },
}

impl ContentPart {
    pub fn text(text: impl Into<String>) -> Self {
        ContentPart::Text { text: text.into() }
    }

    /// An image part from a URL or `data:` URI.
    pub fn image(url: impl Into<String>) -> Self {
        ContentPart::ImageUrl {
            image_url: ImageUrl { url: url.into() },
        }
    }

    /// A file part (e.g. a PDF) from a filename and `data:` URI.
    pub fn file(filename: impl Into<String>, file_data: impl Into<String>) -> Self {
        ContentPart::File {
            file: FileData {
                filename: filename.into(),
                file_data: file_data.into(),
            },
        }
    }
}

/// The `image_url` payload of an image content part.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ImageUrl {
    /// An `http(s)` URL or a `data:<mime>;base64,<...>` URI.
    pub url: String,
}

/// The `file` payload of a document content part.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct FileData {
    pub filename: String,
    /// A `data:<mime>;base64,<...>` URI carrying the document bytes.
    pub file_data: String,
}

/// A message in a chat transcript. Supports plain text, multimodal content
/// (text + images/files), assistant tool calls, and `tool` result messages.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ChatMessage {
    pub role: String,
    // `#[ts(optional)]` mirrors `skip_serializing_if`: these keys are omitted
    // (not sent as null) when None, so the generated TS uses `field?: T`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub content: Option<MessageContent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub name: Option<String>,
    /// The reasoning behind a reply. Saved under a name no server uses, since
    /// some answer with a plain string in `reasoning`.
    #[serde(
        rename = "kept_reasoning",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "ts", ts(skip))]
    pub reasoning: Option<Reasoning>,
}

/// The reasoning behind a reply, kept for the model that wrote it.
///
/// A model remembers nothing between calls. Without its reasoning, every step
/// starts by working out again what the last one had settled. Another model may
/// refuse it or be misled by it, and is never sent it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Reasoning {
    /// The model that wrote the reply. Its server's address is left out, because
    /// a local server comes back on a new port every time it starts.
    pub author: String,
    pub field: ReasoningField,
    pub text: String,
}

/// The name a server gives the reasoning in a message, and so the one it reads
/// back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningField {
    ReasoningContent,
    Reasoning,
}

impl ReasoningField {
    fn name(self) -> &'static str {
        match self {
            Self::ReasoningContent => "reasoning_content",
            Self::Reasoning => "reasoning",
        }
    }
}

impl ChatMessage {
    /// The reasoning a request to `model` carries with this message.
    pub fn reasoning_for(&self, model: &str) -> Option<&Reasoning> {
        self.reasoning.as_ref().filter(|r| r.author == model)
    }

    pub fn system(content: impl Into<String>) -> Self {
        Self::text("system", content)
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self::text("user", content)
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self::text("assistant", content)
    }

    fn text(role: &str, content: impl Into<String>) -> Self {
        Self {
            role: role.into(),
            content: Some(MessageContent::Text(content.into())),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning: None,
        }
    }

    /// Build a `user` message from an ordered list of content parts (text +
    /// attachments). Empty parts collapse to no content.
    pub fn user_parts(parts: Vec<ContentPart>) -> Self {
        Self {
            role: "user".into(),
            content: (!parts.is_empty()).then_some(MessageContent::Parts(parts)),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            reasoning: None,
        }
    }

    /// The message body as plain text (text parts only), if any.
    pub fn content_text(&self) -> Option<String> {
        self.content.as_ref().map(MessageContent::as_text)
    }

    /// Build an assistant message that may carry text, tool calls, or both.
    ///
    /// Empty `content`/`tool_calls` are normalized to `None` so the serialized
    /// message stays minimal (the API treats absent and empty differently).
    pub fn assistant_with_tools(content: String, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: "assistant".into(),
            content: (!content.is_empty()).then_some(MessageContent::Text(content)),
            tool_calls: (!tool_calls.is_empty()).then_some(tool_calls),
            tool_call_id: None,
            name: None,
            reasoning: None,
        }
    }

    /// Build a `tool` result message answering a specific tool call.
    pub fn tool_result(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: "tool".into(),
            content: Some(MessageContent::Text(content.into())),
            tool_calls: None,
            tool_call_id: Some(tool_call_id.into()),
            name: None,
            reasoning: None,
        }
    }
}

/// A tool call requested by the assistant.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type", default = "default_tool_type")]
    pub kind: String,
    pub function: FunctionCall,
}

fn default_tool_type() -> String {
    "function".to_string()
}

/// The function name + JSON-string arguments of a tool call.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct FunctionCall {
    pub name: String,
    /// Arguments as a JSON string (per the OpenAI tool-calling format).
    pub arguments: String,
}

impl FunctionCall {
    /// Parse the `arguments` JSON string into a value.
    pub fn parsed_arguments(&self) -> Result<serde_json::Value, serde_json::Error> {
        if self.arguments.trim().is_empty() {
            Ok(serde_json::json!({}))
        } else {
            serde_json::from_str(&self.arguments)
        }
    }
}

/// How the model should choose tools.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ToolChoice {
    /// `"auto"`, `"none"`, or `"required"`.
    Mode(String),
    /// Force a specific function.
    Function(serde_json::Value),
}

/// Per-stream options. Setting `include_usage` asks an OpenAI-compatible
/// endpoint to emit a final chunk carrying the real token [`Usage`], which we
/// use to calibrate the client-side estimate. Endpoints that don't support it
/// ignore the field, and we fall back to the estimate.
#[derive(Debug, Clone, Serialize)]
pub struct StreamOptions {
    pub include_usage: bool,
}

/// A chat completion request body.
#[derive(Debug, Clone, Serialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<ToolChoice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    pub stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_options: Option<StreamOptions>,
    /// The provider service tier to run on (e.g. `"ultrafast"`), for models
    /// whose catalog entry prices one. `None` leaves the provider's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<String>,
    /// How hard a reasoning model should think (`"low"`, `"medium"`,
    /// `"high"`, …), which the hub maps onto each provider's control.
    /// `None` leaves the model's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// Message indices to mark with an Anthropic-style
    /// `cache_control: {"type": "ephemeral"}` breakpoint when the body is
    /// built (see [`ChatRequest::to_bytes`]). Not part of the wire struct
    /// itself — the marker is applied while serializing so the typed message
    /// structs stay provider-neutral. Empty means no markers.
    #[serde(skip)]
    pub cache_anchors: Vec<usize>,
    /// Only the wire serializer can see a tool round's continuation.
    #[serde(skip)]
    pub continuation: crate::ToolContinuation,
}

impl ChatRequest {
    /// A non-streaming request for `model` over `messages`, no tools.
    pub fn new(model: impl Into<String>, messages: Vec<ChatMessage>) -> Self {
        Self {
            model: model.into(),
            messages,
            tools: Vec::new(),
            tool_choice: None,
            temperature: None,
            max_tokens: None,
            stream: false,
            stream_options: None,
            service_tier: None,
            reasoning_effort: None,
            cache_anchors: Vec::new(),
            continuation: crate::ToolContinuation::default(),
        }
    }

    pub fn with_tools(mut self, tools: Vec<serde_json::Value>) -> Self {
        self.tools = tools;
        self
    }

    pub fn streaming(mut self, stream: bool) -> Self {
        self.stream = stream;
        self.stream_options = stream.then_some(StreamOptions {
            include_usage: true,
        });
        self
    }

    pub fn max_tokens(mut self, max_tokens: usize) -> Self {
        self.max_tokens = Some(max_tokens.min(u32::MAX as usize) as u32);
        self
    }

    /// Run on `tier` (see [`ChatRequest::service_tier`]); `None` keeps the
    /// provider's default.
    pub fn with_service_tier(mut self, tier: Option<String>) -> Self {
        self.service_tier = tier;
        self
    }

    /// Ask for `effort` (see [`ChatRequest::reasoning_effort`]); `None`
    /// leaves the model's default.
    pub fn with_reasoning_effort(mut self, effort: Option<String>) -> Self {
        self.reasoning_effort = effort.filter(|e| !e.is_empty());
        self
    }

    /// Mark `anchors` (message indices) as prompt-cache breakpoints.
    /// Out-of-range indices are ignored at build time.
    pub fn with_cache_anchors(mut self, anchors: Vec<usize>) -> Self {
        self.cache_anchors = anchors;
        self
    }

    /// The JSON body actually sent on the wire, as bytes: the serialized
    /// request, plus `cache_control` markers applied to each anchored message.
    ///
    /// The markers are applied *during* serialization (see `WireRequest`),
    /// so a request is written straight from the typed structs to the output
    /// buffer — no intermediate `serde_json::Value` tree of the whole
    /// transcript (which costs 2–4× the JSON text, per call, on top of the
    /// hydrated attachments).
    ///
    /// The transformation is deterministic — identical requests produce
    /// byte-identical bodies — and shape-preserving for providers that ignore
    /// unknown fields: a text-only anchored message becomes a one-element
    /// content-part array carrying the marker (the form OpenAI-compatible
    /// proxies accept `cache_control` in); an already-multipart message gets
    /// the marker on its last part. Key order is fixed (`type`, payload,
    /// `cache_control`), matching what the previous `Value`-based builder
    /// produced under serde_json's `preserve_order` feature, which every
    /// shipping build enables.
    pub fn to_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(&WireRequest(self))
    }

    /// The wire body as a `serde_json::Value` tree — the parsed form of
    /// [`ChatRequest::to_bytes`], for inspection and tests. The HTTP client
    /// sends the bytes directly and never builds this tree.
    pub fn to_body(&self) -> Result<serde_json::Value, serde_json::Error> {
        serde_json::from_slice(&self.to_bytes()?)
    }

    /// The pre-streaming builder: serialize to a `Value` tree, then patch the
    /// anchored messages in place. Kept only as the reference the byte-identity
    /// tests compare [`ChatRequest::to_bytes`] against.
    #[cfg(test)]
    fn legacy_body(&self) -> serde_json::Value {
        let mut body = serde_json::to_value(self).expect("ChatRequest always serializes");
        if self.cache_anchors.is_empty() {
            return body;
        }
        if let Some(messages) = body.get_mut("messages").and_then(|m| m.as_array_mut()) {
            for &i in &self.cache_anchors {
                if let Some(message) = messages.get_mut(i) {
                    legacy_apply_cache_control(message);
                }
            }
        }
        body
    }
}

/// The legacy in-place `cache_control` patch (see [`ChatRequest::legacy_body`]).
#[cfg(test)]
fn legacy_apply_cache_control(message: &mut serde_json::Value) {
    if message.get("role").and_then(|r| r.as_str()) == Some("system") {
        return;
    }
    let marker = serde_json::json!({ "type": "ephemeral" });
    let Some(content) = message.get_mut("content") else {
        return;
    };
    match content {
        serde_json::Value::String(text) => {
            let part = serde_json::json!({
                "type": "text",
                "text": std::mem::take(text),
                "cache_control": marker,
            });
            *content = serde_json::Value::Array(vec![part]);
        }
        serde_json::Value::Array(parts) => {
            if let Some(last) = parts.last_mut().and_then(|p| p.as_object_mut()) {
                last.insert("cache_control".into(), marker);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Wire view: `ChatRequest` serialized with cache anchors applied on the fly.
//
// These wrappers mirror the derived `Serialize` impls field-for-field (same
// names, same order, same `skip_serializing_if` rules) and differ only where
// an anchored message's content picks up the `cache_control` marker. The
// wrappers are private: the only entry point is `ChatRequest::to_bytes`.
// ---------------------------------------------------------------------------

impl ChatRequest {
    /// Characters of earlier reasoning this request sends back to its model.
    pub fn replayed_reasoning_chars(&self) -> usize {
        let wire = WireMessages::of(self);
        let messages = self.messages.iter().enumerate();
        messages
            .filter_map(|(i, msg)| wire.reasoning(i, msg))
            .map(|(_, text)| text.len())
            .sum()
    }
}

/// `ChatRequest` as it goes on the wire. Mirrors the derived field set of
/// [`ChatRequest`] (minus the skipped `cache_anchors`), routing `messages`
/// through [`WireMessages`] so anchors are applied during serialization.
struct WireRequest<'a>(&'a ChatRequest);

impl Serialize for WireRequest<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let req = self.0;
        let len = 3
            + usize::from(!req.tools.is_empty())
            + usize::from(req.tool_choice.is_some())
            + usize::from(req.temperature.is_some())
            + usize::from(req.max_tokens.is_some())
            + usize::from(req.stream_options.is_some())
            + usize::from(req.service_tier.is_some())
            + usize::from(req.reasoning_effort.is_some());
        let mut s = serializer.serialize_struct("ChatRequest", len)?;
        s.serialize_field("model", &req.model)?;
        s.serialize_field("messages", &WireMessages::of(req))?;
        if !req.tools.is_empty() {
            s.serialize_field("tools", &req.tools)?;
        }
        if let Some(choice) = &req.tool_choice {
            s.serialize_field("tool_choice", choice)?;
        }
        if let Some(temperature) = req.temperature {
            // `serde_json::to_value` widens an `f32` to `f64` before printing
            // (`0.7f32` → `0.699999988079071`); widen the same way so the
            // bytes stay identical to the `Value`-built body.
            s.serialize_field("temperature", &f64::from(temperature))?;
        }
        if let Some(max_tokens) = req.max_tokens {
            s.serialize_field("max_tokens", &max_tokens)?;
        }
        s.serialize_field("stream", &req.stream)?;
        if let Some(options) = &req.stream_options {
            s.serialize_field("stream_options", options)?;
        }
        if let Some(tier) = &req.service_tier {
            s.serialize_field("service_tier", tier)?;
        }
        if let Some(effort) = &req.reasoning_effort {
            s.serialize_field("reasoning_effort", effort)?;
        }
        s.end()
    }
}

/// The `messages` array, each element wrapped in [`WireMessage`] with its
/// anchored flag. Out-of-range anchors simply never match an index.
struct WireMessages<'a> {
    messages: &'a [ChatMessage],
    anchors: &'a [usize],
    model: &'a str,
    continuation: &'a crate::ToolContinuation,
}

impl<'a> WireMessages<'a> {
    fn of(req: &'a ChatRequest) -> Self {
        Self {
            messages: &req.messages,
            anchors: &req.cache_anchors,
            model: &req.model,
            continuation: &req.continuation,
        }
    }

    /// The earlier reasoning message `i` carries back to this model.
    fn reasoning(&self, i: usize, msg: &'a ChatMessage) -> Option<(ReasoningField, &'a str)> {
        if let Some(text) = self.continuation.for_message(self.model, i, msg) {
            return Some((ReasoningField::ReasoningContent, text));
        }
        let kept = msg.reasoning_for(self.model)?;
        Some((kept.field, kept.text.as_str()))
    }
}

impl Serialize for WireMessages<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = serializer.serialize_seq(Some(self.messages.len()))?;
        for (i, msg) in self.messages.iter().enumerate() {
            seq.serialize_element(&WireMessage {
                msg,
                anchored: self.anchors.contains(&i),
                reasoning: self.reasoning(i, msg),
            })?;
        }
        seq.end()
    }
}

/// One message on the wire. Mirrors the derived [`ChatMessage`] serialization
/// exactly, except that an anchored message's content is emitted through
/// [`AnchoredContent`], and its reasoning in the field its reader looks in.
///
/// `system` messages are never marked even when anchored: proxies that
/// translate to the Anthropic Messages API reject a parts-form system message
/// ("use the top-level 'system' parameter"), and a breakpoint on a *later*
/// message caches the whole prefix — system prompt and tools included —
/// anyway. Messages with no content (e.g. a tool-call-only assistant turn) have
/// nothing to mark and serialize unchanged.
struct WireMessage<'a> {
    msg: &'a ChatMessage,
    anchored: bool,
    reasoning: Option<(ReasoningField, &'a str)>,
}

impl Serialize for WireMessage<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let msg = self.msg;
        let len = 1
            + usize::from(msg.content.is_some())
            + usize::from(msg.tool_calls.is_some())
            + usize::from(msg.tool_call_id.is_some())
            + usize::from(msg.name.is_some())
            + usize::from(self.reasoning.is_some());
        let mut s = serializer.serialize_struct("ChatMessage", len)?;
        s.serialize_field("role", &msg.role)?;
        if let Some(content) = &msg.content {
            if self.anchored && msg.role != "system" {
                s.serialize_field("content", &AnchoredContent(content))?;
            } else {
                s.serialize_field("content", content)?;
            }
        }
        if let Some((field, text)) = self.reasoning {
            s.serialize_field(field.name(), text)?;
        }
        if let Some(tool_calls) = &msg.tool_calls {
            s.serialize_field("tool_calls", tool_calls)?;
        }
        if let Some(id) = &msg.tool_call_id {
            s.serialize_field("tool_call_id", id)?;
        }
        if let Some(name) = &msg.name {
            s.serialize_field("name", name)?;
        }
        s.end()
    }
}

/// Message content carrying the cache breakpoint. String content is wrapped
/// into a single marked text part (the marker rides on parts, not bare
/// strings); multipart content marks its last part; an empty parts array has
/// no last part and serializes as `[]`.
struct AnchoredContent<'a>(&'a MessageContent);

impl Serialize for AnchoredContent<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        match self.0 {
            MessageContent::Text(text) => {
                let mut seq = serializer.serialize_seq(Some(1))?;
                seq.serialize_element(&MarkedPart::Text(text))?;
                seq.end()
            }
            MessageContent::Parts(parts) => {
                let mut seq = serializer.serialize_seq(Some(parts.len()))?;
                let last = parts.len().checked_sub(1);
                for (i, part) in parts.iter().enumerate() {
                    if Some(i) == last {
                        seq.serialize_element(&MarkedPart::Existing(part))?;
                    } else {
                        seq.serialize_element(part)?;
                    }
                }
                seq.end()
            }
        }
    }
}

/// A content part with `cache_control` appended after its regular fields —
/// the derived `{"type": ..., <payload>}` shape of [`ContentPart`] plus the
/// marker as the final key.
enum MarkedPart<'a> {
    /// A bare string wrapped into a text part.
    Text(&'a str),
    /// An existing part, re-emitted with the marker.
    Existing(&'a ContentPart),
}

impl Serialize for MarkedPart<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut s = serializer.serialize_struct("ContentPart", 3)?;
        match self {
            MarkedPart::Text(text) => {
                s.serialize_field("type", "text")?;
                s.serialize_field("text", text)?;
            }
            MarkedPart::Existing(ContentPart::Text { text }) => {
                s.serialize_field("type", "text")?;
                s.serialize_field("text", text)?;
            }
            MarkedPart::Existing(ContentPart::ImageUrl { image_url }) => {
                s.serialize_field("type", "image_url")?;
                s.serialize_field("image_url", image_url)?;
            }
            MarkedPart::Existing(ContentPart::File { file }) => {
                s.serialize_field("type", "file")?;
                s.serialize_field("file", file)?;
            }
        }
        s.serialize_field("cache_control", &CacheMarker)?;
        s.end()
    }
}

/// `{"type":"ephemeral"}` — the Anthropic-style prompt-cache breakpoint.
struct CacheMarker;

impl Serialize for CacheMarker {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut s = serializer.serialize_struct("CacheControl", 1)?;
        s.serialize_field("type", "ephemeral")?;
        s.end()
    }
}

/// A full (non-streaming) chat completion response.
#[derive(Debug, Clone, Deserialize)]
pub struct ChatResponse {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub model: String,
    pub choices: Vec<Choice>,
    #[serde(default)]
    pub usage: Option<Usage>,
    /// The service tier the endpoint says it served (and billed) the call
    /// on. `None` when it doesn't say.
    #[serde(default)]
    pub service_tier: Option<String>,
}

impl ChatResponse {
    /// The first choice's message, if any.
    pub fn message(&self) -> Option<&ChatMessage> {
        self.choices.first().map(|c| &c.message)
    }

    /// The first choice's finish reason, if any.
    pub fn finish_reason(&self) -> Option<&str> {
        self.choices
            .first()
            .and_then(|c| c.finish_reason.as_deref())
    }

    /// True if the model is asking to call tools.
    pub fn wants_tools(&self) -> bool {
        self.finish_reason() == Some("tool_calls")
            || self
                .message()
                .and_then(|m| m.tool_calls.as_ref())
                .is_some_and(|t| !t.is_empty())
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Choice {
    #[serde(default)]
    pub index: u32,
    pub message: ChatMessage,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub prompt_tokens: u32,
    #[serde(default)]
    pub completion_tokens: u32,
    /// A breakdown of the output total. Reasoning is already included.
    #[serde(default)]
    pub completion_tokens_details: Option<CompletionTokensDetails>,
    #[serde(default)]
    pub total_tokens: u32,
    /// OpenAI-style cache detail (`prompt_tokens_details.cached_tokens`),
    /// reported by endpoints with automatic prompt caching. `None` when the
    /// endpoint doesn't report cache activity — distinct from a reported 0.
    #[serde(default)]
    pub prompt_tokens_details: Option<PromptTokensDetails>,
    /// Anthropic-style flat cache fields, passed through verbatim by some
    /// OpenAI-compatible proxies fronting Anthropic models.
    #[serde(default)]
    pub cache_read_input_tokens: Option<u32>,
    #[serde(default)]
    pub cache_creation_input_tokens: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub struct CompletionTokensDetails {
    #[serde(default)]
    pub reasoning_tokens: Option<u32>,
}

/// The `prompt_tokens_details` object of an OpenAI-style usage block.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub struct PromptTokensDetails {
    #[serde(default)]
    pub cached_tokens: u32,
}

impl Usage {
    /// Absent for providers that report only the aggregate output.
    pub fn reasoning_tokens(&self) -> Option<u32> {
        self.completion_tokens_details?.reasoning_tokens
    }

    /// Prompt tokens served from the provider's prompt cache this call (billed
    /// at the discounted cache-read rate), whichever wire shape reported them.
    /// 0 when the endpoint reports no cache activity.
    pub fn cached_prompt_tokens(&self) -> u32 {
        self.cache_read_input_tokens
            .or(self.prompt_tokens_details.map(|d| d.cached_tokens))
            .unwrap_or(0)
    }

    /// Tokens written into the provider's prompt cache this call (billed at
    /// the cache-write premium). Only Anthropic-style endpoints report this.
    pub fn cache_write_tokens(&self) -> u32 {
        self.cache_creation_input_tokens.unwrap_or(0)
    }
}

/// A single streaming chunk (`chat.completion.chunk`).
#[derive(Debug, Clone, Deserialize)]
pub struct ChatChunk {
    #[serde(default)]
    pub choices: Vec<ChunkChoice>,
    /// Real token usage, present only on the final chunk when the request set
    /// `stream_options.include_usage` (and the endpoint honors it).
    #[serde(default)]
    pub usage: Option<Usage>,
    /// The service tier the endpoint served the call on, which OpenAI and
    /// the Oxen hub repeat on every chunk. `None` when it doesn't say.
    #[serde(default)]
    pub service_tier: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChunkChoice {
    #[serde(default)]
    pub delta: Delta,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

/// The incremental delta carried by a streaming chunk.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Delta {
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    /// A thinking model's reasoning, as llama-server streams it.
    #[serde(default)]
    pub reasoning_content: Option<String>,
    /// The same, as OpenRouter-style endpoints name it.
    #[serde(default)]
    pub reasoning: Option<String>,
    #[serde(default)]
    pub tool_calls: Option<Vec<serde_json::Value>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- Wire-format golden tests -----------------------------------------
    // Pin the exact JSON shapes the desktop UI and stored transcripts depend
    // on. The untagged `MessageContent` is the fragile one: text must serialize
    // as a bare string, attachments as a tagged-part array. If these change, the
    // hand-mirrored TS in app/src and any consumer parsing break — so a wire
    // change must update these (and regenerate bindings.ts) deliberately.

    #[test]
    fn text_message_serializes_content_as_a_bare_string() {
        let json = serde_json::to_value(ChatMessage::user("hi")).unwrap();
        assert_eq!(json, serde_json::json!({ "role": "user", "content": "hi" }));
    }

    #[test]
    fn multimodal_message_serializes_content_as_a_tagged_part_array() {
        let msg = ChatMessage::user_parts(vec![
            ContentPart::text("look"),
            ContentPart::image("data:image/png;base64,AAAA"),
            ContentPart::file("a.pdf", "data:application/pdf;base64,BBBB"),
        ]);
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "role": "user",
                "content": [
                    { "type": "text", "text": "look" },
                    { "type": "image_url", "image_url": { "url": "data:image/png;base64,AAAA" } },
                    { "type": "file", "file": { "filename": "a.pdf", "file_data": "data:application/pdf;base64,BBBB" } }
                ]
            })
        );
    }

    #[test]
    fn assistant_tool_call_uses_type_field_and_omits_empty_content() {
        let msg = ChatMessage::assistant_with_tools(
            String::new(),
            vec![ToolCall {
                id: "call_1".into(),
                kind: "function".into(),
                function: FunctionCall {
                    name: "read_file".into(),
                    arguments: "{\"path\":\"a.rs\"}".into(),
                },
            }],
        );
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["tool_calls"][0]["type"], "function");
        assert_eq!(json["tool_calls"][0]["function"]["name"], "read_file");
        // Empty assistant text is dropped, not sent as "".
        assert!(json.get("content").is_none());
    }

    #[test]
    fn tool_result_round_trips_with_tool_call_id() {
        let msg = ChatMessage::tool_result("call_1".to_string(), "42".to_string());
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["role"], "tool");
        assert_eq!(json["tool_call_id"], "call_1");
        assert_eq!(json["content"], "42");
        // Re-parsing yields the same message (the wire format is lossless).
        let back: ChatMessage = serde_json::from_value(json).unwrap();
        assert_eq!(back, msg);
    }

    #[test]
    fn request_omits_empty_tools_and_none_fields() {
        let req = ChatRequest::new("claude-opus-4-8", vec![ChatMessage::user("hi")]);
        let json = serde_json::to_value(&req).unwrap();
        assert_eq!(json["model"], "claude-opus-4-8");
        assert_eq!(json["stream"], false);
        assert!(json.get("tools").is_none());
        assert!(json.get("temperature").is_none());
    }

    #[test]
    fn usage_parses_cached_tokens_in_both_wire_shapes() {
        // OpenAI-style nested detail.
        let openai: Usage = serde_json::from_str(
            r#"{"prompt_tokens":1000,"completion_tokens":50,"total_tokens":1050,
                "prompt_tokens_details":{"cached_tokens":900}}"#,
        )
        .unwrap();
        assert_eq!(openai.cached_prompt_tokens(), 900);
        assert_eq!(openai.cache_write_tokens(), 0);

        // Anthropic-style flat fields (passed through by some proxies).
        let anthropic: Usage = serde_json::from_str(
            r#"{"prompt_tokens":100,"completion_tokens":50,
                "cache_read_input_tokens":800,"cache_creation_input_tokens":200}"#,
        )
        .unwrap();
        assert_eq!(anthropic.cached_prompt_tokens(), 800);
        assert_eq!(anthropic.cache_write_tokens(), 200);

        // Neither shape → 0s, and the legacy three-field body still parses.
        let plain: Usage =
            serde_json::from_str(r#"{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}"#)
                .unwrap();
        assert_eq!(plain.cached_prompt_tokens(), 0);
        assert_eq!(plain.cache_write_tokens(), 0);
    }

    #[test]
    fn cache_anchors_mark_string_and_multipart_content() {
        let req = ChatRequest::new(
            "claude-opus-4-8",
            vec![
                ChatMessage::system("be helpful"),
                ChatMessage::user("plain question"),
                ChatMessage::user_parts(vec![
                    ContentPart::text("look"),
                    ContentPart::image("data:image/png;base64,AAAA"),
                ]),
            ],
        )
        .with_cache_anchors(vec![0, 1, 2, 99]); // out-of-range index is ignored

        let body = req.to_body().unwrap();
        // A system message is never converted to parts, even when anchored —
        // proxies translating to the Anthropic API reject that form.
        assert_eq!(body["messages"][0]["content"], "be helpful");
        // String content wraps into a single marked text part…
        assert_eq!(
            body["messages"][1]["content"],
            serde_json::json!([{
                "type": "text",
                "text": "plain question",
                "cache_control": { "type": "ephemeral" }
            }])
        );
        // …and multipart content marks its last part only.
        let parts = body["messages"][2]["content"].as_array().unwrap();
        assert!(parts[0].get("cache_control").is_none());
        assert_eq!(
            parts[1]["cache_control"],
            serde_json::json!({"type": "ephemeral"})
        );
    }

    #[test]
    fn to_body_without_anchors_matches_plain_serialization() {
        // No anchors → the wire body is byte-identical to the serde form, and
        // the anchor field itself never serializes.
        let req = ChatRequest::new("m", vec![ChatMessage::user("hi")]);
        assert_eq!(req.to_body().unwrap(), serde_json::to_value(&req).unwrap());
        assert!(req.to_body().unwrap().get("cache_anchors").is_none());

        let anchored =
            ChatRequest::new("m", vec![ChatMessage::user("hi")]).with_cache_anchors(vec![0]);
        assert!(anchored.to_body().unwrap().get("cache_anchors").is_none());
    }

    #[test]
    fn a_replys_reasoning_goes_back_only_to_the_model_that_wrote_it() {
        let plain = ChatMessage::assistant("The project is ox-cart.");
        let mut message = plain.clone();
        message.reasoning = Some(Reasoning {
            author: "deepseek-v4".into(),
            field: ReasoningField::ReasoningContent,
            text: "The folder says ox-cart.".into(),
        });
        let saved = serde_json::to_string(&message).unwrap();
        assert_eq!(
            serde_json::from_str::<ChatMessage>(&saved).unwrap(),
            message
        );

        let sent_to = |model: &str| -> serde_json::Value {
            let request = ChatRequest::new(model, vec![message.clone()]);
            request.to_body().unwrap()["messages"][0].clone()
        };
        assert_eq!(
            sent_to("deepseek-v4"),
            serde_json::json!({
                "role": "assistant",
                "content": "The project is ox-cart.",
                "reasoning_content": "The folder says ox-cart.",
            })
        );
        let without = serde_json::to_value(&plain).unwrap();
        assert_eq!(sent_to("claude-opus-5-6"), without);
    }

    #[test]
    fn service_tier_rides_the_wire_only_when_set() {
        let plain = ChatRequest::new("m", vec![ChatMessage::user("hi")]);
        assert!(plain.to_body().unwrap().get("service_tier").is_none());

        let fast = ChatRequest::new("gpt-6-1-sol", vec![ChatMessage::user("hi")])
            .streaming(true)
            .with_service_tier(Some("ultrafast".into()));
        let body = fast.to_body().unwrap();
        assert_eq!(body["service_tier"], "ultrafast");
        assert_eq!(body, serde_json::to_value(&fast).unwrap());
    }

    #[test]
    fn reasoning_effort_rides_the_wire_only_when_set() {
        let plain = ChatRequest::new("m", vec![ChatMessage::user("hi")]);
        assert!(plain.to_body().unwrap().get("reasoning_effort").is_none());
        let blank = plain.clone().with_reasoning_effort(Some(String::new()));
        assert!(blank.to_body().unwrap().get("reasoning_effort").is_none());

        let low = plain.with_reasoning_effort(Some("low".into()));
        let body = low.to_body().unwrap();
        assert_eq!(body["reasoning_effort"], "low");
        assert_eq!(body, serde_json::to_value(&low).unwrap());
    }

    /// Whether this build's `serde_json` keeps map insertion order. Every
    /// shipping build enables `preserve_order` (the app and the agent graph
    /// pull it in); a `-p harness-llm`-only build doesn't, and there the
    /// legacy `Value` builder sorted the injected marker's keys alphabetically,
    /// so only structural equality is meaningful.
    fn preserve_order_enabled() -> bool {
        serde_json::to_vec(&serde_json::json!({"z": 1, "a": 2})).unwrap() == br#"{"z":1,"a":2}"#
    }

    /// `to_bytes()` must reproduce the legacy `Value`-built body: structurally
    /// in every build, and byte-for-byte wherever the legacy key order is
    /// defined (i.e. with `preserve_order`, as shipped).
    fn assert_wire_matches_legacy(req: &ChatRequest) {
        let bytes = req.to_bytes().unwrap();
        let legacy = req.legacy_body();
        let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed, legacy, "wire body differs structurally from legacy");
        if preserve_order_enabled() {
            assert_eq!(
                String::from_utf8(bytes).unwrap(),
                serde_json::to_string(&legacy).unwrap(),
                "wire bytes differ from the legacy body"
            );
        }
        // `to_body` is the parsed form of the same bytes.
        assert_eq!(req.to_body().unwrap(), legacy);
    }

    /// One of every message shape the agent produces (plus a few edge cases),
    /// so the anchor sweep below covers each variant as the anchored message.
    fn every_message_shape() -> Vec<ChatMessage> {
        let call = |id: &str, name: &str, args: &str| ToolCall {
            id: id.into(),
            kind: "function".into(),
            function: FunctionCall {
                name: name.into(),
                arguments: args.into(),
            },
        };
        vec![
            // 0: system text — never marked.
            ChatMessage::system("be helpful \"quoted\" \\ back\nslash\ttab \u{1F600} é"),
            // 1: user text needing JSON escapes.
            ChatMessage::user("plain \"question\"\n<tag> & \u{0007} bell"),
            // 2: multipart with image + file parts (last part gets the marker).
            ChatMessage::user_parts(vec![
                ContentPart::text("look"),
                ContentPart::image("data:image/png;base64,AAAA"),
                ContentPart::file("doc.pdf", "data:application/pdf;base64,JVBERi0="),
            ]),
            // 3: tool-call-only assistant turn — no content, nothing to mark.
            ChatMessage::assistant_with_tools(
                String::new(),
                vec![call("c1", "read_file", r#"{"path":"a.rs"}"#)],
            ),
            // 4: tool result with tool_call_id.
            ChatMessage::tool_result("c1", "{\"ok\":true,\"lines\":[1,2,3]}"),
            // 5: assistant text + tool calls together.
            ChatMessage::assistant_with_tools(
                "let me check".into(),
                vec![call("c2", "shell", ""), call("c3", "web_search", "{}")],
            ),
            // 6: a `name`d message (every optional field populated).
            ChatMessage {
                role: "user".into(),
                content: Some(MessageContent::Text("named".into())),
                tool_calls: None,
                tool_call_id: Some("c9".into()),
                name: Some("alice".into()),
                reasoning: None,
            },
            // 7: explicit empty parts array — no last part to mark.
            ChatMessage {
                role: "user".into(),
                content: Some(MessageContent::Parts(vec![])),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                reasoning: None,
            },
            // 8: multipart whose last part is text.
            ChatMessage::user_parts(vec![
                ContentPart::image("data:image/jpeg;base64,/9j/"),
                ContentPart::text("caption"),
            ]),
            // 9: a system message in multipart form — still never marked.
            ChatMessage {
                role: "system".into(),
                content: Some(MessageContent::Parts(vec![ContentPart::text("sys")])),
                tool_calls: None,
                tool_call_id: None,
                name: None,
                reasoning: None,
            },
            // 10: plain assistant text; 11: tool result on a bare-string body.
            ChatMessage::assistant("done"),
            ChatMessage::tool_result("c2", "exit 0"),
        ]
    }

    /// A request exercising every optional request-level field.
    fn full_request(messages: Vec<ChatMessage>) -> ChatRequest {
        let mut req = ChatRequest::new("claude-opus-4-8", messages)
            .with_tools(vec![
                serde_json::json!({"type":"function","function":{"name":"read_file",
                    "description":"Read","parameters":{"type":"object",
                    "properties":{"path":{"type":"string"},"n":{"type":"number","default":1.5}},
                    "required":["path"]}}}),
                serde_json::json!({"type":"function","function":{"name":"noop",
                    "parameters":{"type":"object","properties":{}}}}),
            ])
            .max_tokens(4096)
            .streaming(true);
        req.tool_choice = Some(ToolChoice::Mode("auto".into()));
        req.temperature = Some(0.7);
        req
    }

    #[test]
    fn wire_bytes_match_legacy_body_without_anchors() {
        let req = ChatRequest::new("m", every_message_shape());
        assert_wire_matches_legacy(&req);
        // No anchors → identical to the plain derived serialization, in every
        // build (no injected maps, so no key-order question).
        assert_eq!(req.to_bytes().unwrap(), serde_json::to_vec(&req).unwrap());

        let full = full_request(every_message_shape());
        assert_wire_matches_legacy(&full);
        // `temperature` is the one field where the derived serializer and the
        // legacy `Value` body disagree (`0.7` vs the f64 widening); the wire
        // follows the legacy body, so compare the derived form without it.
        let mut no_temp = full_request(every_message_shape());
        no_temp.temperature = None;
        assert_wire_matches_legacy(&no_temp);
        assert_eq!(
            no_temp.to_bytes().unwrap(),
            serde_json::to_vec(&no_temp).unwrap()
        );

        // A forced tool choice and a non-streaming request too.
        let mut forced = ChatRequest::new("m", vec![ChatMessage::user("hi")]).with_tools(vec![
            serde_json::json!({"type":"function","function":{"name":"f"}}),
        ]);
        forced.tool_choice = Some(ToolChoice::Function(
            serde_json::json!({"type":"function","function":{"name":"f"}}),
        ));
        assert_wire_matches_legacy(&forced);
        assert_eq!(
            forced.to_bytes().unwrap(),
            serde_json::to_vec(&forced).unwrap()
        );
    }

    #[test]
    fn wire_bytes_match_legacy_body_for_every_anchor_position() {
        let messages = every_message_shape();
        // Each index alone — string content, multipart, system (untouched),
        // tool-call-only (untouched), tool result, named, empty parts, …
        for i in 0..messages.len() {
            let req = full_request(messages.clone()).with_cache_anchors(vec![i]);
            assert_wire_matches_legacy(&req);
        }
        // Out of range, duplicates, several at once, and an unsorted set.
        for anchors in [
            vec![99],
            vec![1, 1],
            vec![0, 1, 2, 99],
            vec![8, 2, 4],
            (0..messages.len() + 3).collect(),
        ] {
            let req = full_request(messages.clone()).with_cache_anchors(anchors);
            assert_wire_matches_legacy(&req);
        }
    }

    #[test]
    fn wire_bytes_use_the_shipped_key_order_for_markers() {
        // The exact bytes, independent of this build's serde_json features:
        // `type`, payload, `cache_control` — the order the legacy builder
        // produced under `preserve_order`, which is what every shipping build
        // (and every proxy that has cached on it) has seen.
        let req = ChatRequest::new(
            "m",
            vec![
                ChatMessage::system("s"),
                ChatMessage::user("q"),
                ChatMessage::user_parts(vec![
                    ContentPart::text("look"),
                    ContentPart::image("data:image/png;base64,AAAA"),
                ]),
                ChatMessage::user_parts(vec![ContentPart::file("d.pdf", "data:x;base64,QQ==")]),
            ],
        )
        .with_cache_anchors(vec![0, 1, 2, 3]);
        let body = String::from_utf8(req.to_bytes().unwrap()).unwrap();
        assert_eq!(
            body,
            concat!(
                r#"{"model":"m","messages":["#,
                r#"{"role":"system","content":"s"},"#,
                r#"{"role":"user","content":[{"type":"text","text":"q","cache_control":{"type":"ephemeral"}}]},"#,
                r#"{"role":"user","content":[{"type":"text","text":"look"},"#,
                r#"{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"},"cache_control":{"type":"ephemeral"}}]},"#,
                r#"{"role":"user","content":[{"type":"file","file":{"filename":"d.pdf","file_data":"data:x;base64,QQ=="},"cache_control":{"type":"ephemeral"}}]}"#,
                r#"],"stream":false}"#,
            )
        );
        assert!(!body.contains("cache_anchors"));
    }

    #[test]
    fn wire_temperature_widens_like_the_value_builder() {
        // `to_value(0.7f32)` prints the f64 widening; the streaming path must
        // print the same digits, not the shorter f32 form.
        let mut req = ChatRequest::new("m", vec![ChatMessage::user("hi")]);
        req.temperature = Some(0.7);
        let body = String::from_utf8(req.to_bytes().unwrap()).unwrap();
        assert!(
            body.contains(r#""temperature":0.699999988079071"#),
            "got {body}"
        );
        assert_wire_matches_legacy(&req);
    }

    #[test]
    fn assistant_with_tools_normalizes_empty_fields() {
        // Text-only: empty tool calls are dropped.
        let text = ChatMessage::assistant_with_tools("hi".into(), vec![]);
        assert_eq!(text.content_text().as_deref(), Some("hi"));
        assert!(text.tool_calls.is_none());

        // Tool-call-only: empty content is dropped.
        let call = ToolCall {
            id: "c1".into(),
            kind: "function".into(),
            function: FunctionCall {
                name: "read_file".into(),
                arguments: "{}".into(),
            },
        };
        let tools = ChatMessage::assistant_with_tools(String::new(), vec![call]);
        assert!(tools.content.is_none());
        assert_eq!(tools.tool_calls.unwrap().len(), 1);
    }

    #[test]
    fn tool_result_message_serializes_with_tool_call_id() {
        let msg = ChatMessage::tool_result("call_1", "{\"ok\":true}");
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["role"], "tool");
        assert_eq!(json["tool_call_id"], "call_1");
        assert!(json.get("tool_calls").is_none());
    }

    #[test]
    fn text_message_content_serializes_as_a_bare_string() {
        // The wire format for text-only messages must stay a JSON string so the
        // representation is unchanged from before multimodal support.
        let msg = ChatMessage::user("hello ox");
        let json = serde_json::to_value(&msg).unwrap();
        assert_eq!(json["content"], "hello ox");
        assert!(json["content"].is_string());
    }

    #[test]
    fn multimodal_user_message_serializes_as_content_parts() {
        let msg = ChatMessage::user_parts(vec![
            ContentPart::text("describe this"),
            ContentPart::image("data:image/png;base64,AAAA"),
        ]);
        let json = serde_json::to_value(&msg).unwrap();
        let parts = json["content"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[0]["text"], "describe this");
        assert_eq!(parts[1]["type"], "image_url");
        assert_eq!(parts[1]["image_url"]["url"], "data:image/png;base64,AAAA");
    }

    #[test]
    fn file_content_part_serializes_with_filename_and_data() {
        let part = ContentPart::file("paper.pdf", "data:application/pdf;base64,JVBER");
        let json = serde_json::to_value(&part).unwrap();
        assert_eq!(json["type"], "file");
        assert_eq!(json["file"]["filename"], "paper.pdf");
        assert_eq!(
            json["file"]["file_data"],
            "data:application/pdf;base64,JVBER"
        );
    }

    #[test]
    fn content_round_trips_through_json_for_both_shapes() {
        for msg in [
            ChatMessage::user("plain text"),
            ChatMessage::user_parts(vec![
                ContentPart::text("look"),
                ContentPart::image("data:image/jpeg;base64,ZZ"),
            ]),
        ] {
            let json = serde_json::to_string(&msg).unwrap();
            let back: ChatMessage = serde_json::from_str(&json).unwrap();
            assert_eq!(msg, back);
        }
    }

    #[test]
    fn attachment_budget_far_exceeds_text_and_distinguishes_kinds() {
        // A short data URI for an image must budget for its real tile cost, not
        // its (tiny) string length — otherwise a screenshot silently overflows.
        let img = MessageContent::Parts(vec![ContentPart::image("data:image/png;base64,AAAA")]);
        let pdf = MessageContent::Parts(vec![ContentPart::file(
            "a.pdf",
            "data:application/pdf;base64,AAAA",
        )]);
        // Both vastly exceed their literal length, and a file costs more than an image.
        assert!(img.budget_len() > 1_000);
        assert!(pdf.budget_len() > img.budget_len());
        // Text is still budgeted by its actual length.
        assert_eq!(MessageContent::Text("hello".into()).budget_len(), 5);
    }

    #[test]
    fn image_budget_is_fixed_regardless_of_data_uri_size() {
        // A multi-megabyte base64 image must not inflate the token estimate — it's
        // capped at the fixed tile cost. Otherwise a large screenshot would count
        // as millions of "chars" and falsely trip the context-window guard.
        let small = MessageContent::Parts(vec![ContentPart::image("data:image/png;base64,AAAA")]);
        let huge = MessageContent::Parts(vec![ContentPart::image(format!(
            "data:image/png;base64,{}",
            "A".repeat(5_000_000)
        ))]);
        assert_eq!(small.budget_len(), huge.budget_len());
    }

    #[test]
    fn content_text_extracts_text_parts_only() {
        let parts = MessageContent::Parts(vec![
            ContentPart::text("a"),
            ContentPart::image("data:image/png;base64,QQ"),
            ContentPart::text("b"),
        ]);
        assert_eq!(parts.as_text(), "ab");
        assert!(!parts.is_text_only());
        assert!(MessageContent::Text("x".into()).is_text_only());
    }

    #[test]
    fn parses_tool_call_response_and_detects_intent() {
        let body = serde_json::json!({
            "id": "chatcmpl-1",
            "model": "gpt-5-4-2026-03-05",
            "choices": [{
                "index": 0,
                "finish_reason": "tool_calls",
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_abc",
                        "type": "function",
                        "function": { "name": "get_weather", "arguments": "{\"city\":\"Paris\"}" }
                    }]
                }
            }]
        });
        let resp: ChatResponse = serde_json::from_value(body).unwrap();
        assert!(resp.wants_tools());
        let call = &resp.message().unwrap().tool_calls.as_ref().unwrap()[0];
        assert_eq!(call.function.name, "get_weather");
        assert_eq!(call.function.parsed_arguments().unwrap()["city"], "Paris");
    }

    #[test]
    fn parses_streaming_chunk_delta() {
        let line = r#"{"id":"x","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"hello"},"finish_reason":null}]}"#;
        let chunk: ChatChunk = serde_json::from_str(line).unwrap();
        assert_eq!(chunk.choices[0].delta.content.as_deref(), Some("hello"));
    }
}

/// TypeScript binding generation for the wire types, behind the `ts` feature.
///
/// `app/src/lib/types.ts` re-exports the generated `bindings.ts`, so the desktop
/// UI's view of these types is derived from the Rust source of truth rather than
/// hand-mirrored. Regenerate after changing a wire type with:
///
/// ```text
/// cargo test -p harness-llm --features ts -- --ignored generate_bindings
/// ```
///
/// `bindings_are_up_to_date` then guards against forgetting to (run it with the
/// `ts` feature in CI).
#[cfg(all(test, feature = "ts"))]
mod bindings {
    use super::*;
    use ts_rs::TS;

    const BINDINGS_PATH: &str =
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../app/src/lib/bindings.ts");

    /// The full generated `bindings.ts` contents: a header plus each wire type's
    /// TypeScript declaration.
    fn generated() -> String {
        let mut out = String::from(
            "// @generated by harness-llm — DO NOT EDIT.\n\
             // Regenerate: cargo test -p harness-llm --features ts -- --ignored generate_bindings\n\
             // The Rust wire types in crates/harness-llm/src/types.rs are the source of truth.\n\n",
        );
        for decl in [
            ChatMessage::decl(),
            MessageContent::decl(),
            ContentPart::decl(),
            ImageUrl::decl(),
            FileData::decl(),
            ToolCall::decl(),
            FunctionCall::decl(),
        ] {
            out.push_str("export ");
            out.push_str(&decl);
            out.push('\n');
        }
        out
    }

    #[test]
    #[ignore = "writes app/src/lib/bindings.ts; run explicitly to regenerate"]
    fn generate_bindings() {
        std::fs::write(BINDINGS_PATH, generated()).expect("writing bindings.ts");
    }

    #[test]
    fn bindings_are_up_to_date() {
        let on_disk = std::fs::read_to_string(BINDINGS_PATH).unwrap_or_default();
        assert_eq!(
            on_disk,
            generated(),
            "bindings.ts is out of date — regenerate with: \
             cargo test -p harness-llm --features ts -- --ignored generate_bindings"
        );
    }
}
