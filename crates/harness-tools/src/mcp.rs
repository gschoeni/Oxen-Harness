//! MCP tools over streamable HTTP or a session-owned stdio process.
//!
//! Tools are named `mcp__<server>__<tool>` to match Claude Code, which lets a prompt written for one work in the
//! other.
//!
//! An answer can come in an event stream, after progress and log messages, which are skipped. Reading stops at the
//! answer, since a server may keep the stream open after it.

mod stdio;
pub use stdio::connect_stdio;

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{watch, Mutex};

use crate::{http_body, CallContext, Concurrency, Tool, ToolError};

const PROTOCOL_VERSION: &str = "2025-06-18";
const SETUP_TIMEOUT: Duration = Duration::from_secs(30);
// A tool that renders a video answers when the render is done, which can take several minutes.
const CALL_TIMEOUT: Duration = Duration::from_secs(15 * 60);
// The longest name OpenAI-style tool definitions accept.
const MAX_NAME: usize = 64;
/// The most of one message to hold in memory. Generous, since pictures can come back inside one.
const MAX_MESSAGE: usize = 32 * 1024 * 1024;

#[derive(Default, Clone)]
pub struct McpConfig {
    pub servers: BTreeMap<String, McpServer>,
}

/// This matches Claude Code's `.mcp.json`, whose entries can be copied over as they are. Each is read on its own,
/// because some run as commands, which this client can't reach, and one of those must not take the others down.
#[derive(Deserialize)]
struct ConfigFile {
    #[serde(default, alias = "mcpServers")]
    servers: BTreeMap<String, Value>,
}

#[derive(Clone, Deserialize)]
pub struct McpServer {
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Sent as a bearer token. It can change while connected, and then a new session is opened, because the old one
    /// belongs to the account before.
    #[serde(skip)]
    pub key: Option<watch::Receiver<String>>,
}

impl McpConfig {
    /// The strings are notes for the user. A missing file gets none, because not having one is the ordinary case.
    pub fn load(path: &Path) -> (Self, Vec<String>) {
        let mut config = Self::default();
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => return (config, Vec::new()),
            Err(e) => return (config, vec![format!("{}: {e}", path.display())]),
        };
        let file = match serde_json::from_str::<ConfigFile>(&text) {
            Ok(file) => file,
            Err(e) => return (config, vec![format!("{}: {e}", path.display())]),
        };
        let mut problems = Vec::new();
        for (name, entry) in file.servers {
            match McpServer::from_entry(entry) {
                Ok(server) => {
                    config.servers.insert(name, server);
                }
                Err(e) => problems.push(format!("{}: server {name} skipped: {e}", path.display())),
            }
        }
        (config, problems)
    }
}

impl McpServer {
    fn from_entry(entry: Value) -> Result<Self, String> {
        let command = entry.get("command").is_some();
        let mut server: Self = serde_json::from_value(entry).map_err(|e| {
            if command {
                "it runs as a local command, and only servers reached over HTTP are supported"
                    .to_string()
            } else {
                e.to_string()
            }
        })?;
        for value in server.headers.values_mut() {
            *value = expand(value)?;
        }
        Ok(server)
    }
}

/// This decides who gets the user's Hub key. Both URLs go through the parser that sends the request, because reading
/// the host any other way can disagree with it: `http://hub.oxen.ai:x@evil.example` goes to `evil.example`.
pub fn same_origin(a: &str, b: &str) -> bool {
    match (reqwest::Url::parse(a), reqwest::Url::parse(b)) {
        (Ok(a), Ok(b)) => a.origin() == b.origin(),
        _ => false,
    }
}

pub struct Connected {
    pub tools: Vec<Arc<dyn Tool>>,
    pub instructions: Option<String>,
}

/// `limit` covers a server's whole setup, since one that answers every request slowly holds up startup as much as one
/// that never answers.
pub async fn connect_all(
    config: &McpConfig,
    limit: Duration,
) -> Vec<(String, Result<Connected, String>)> {
    let connecting: Vec<_> = config
        .servers
        .iter()
        .map(|(name, server)| {
            let (task_name, server) = (name.clone(), server.clone());
            let task = tokio::spawn(async move {
                tokio::time::timeout(limit, connect(&task_name, &server))
                    .await
                    .unwrap_or_else(|_| Err(format!("it wasn't ready within {limit:?}")))
            });
            (name.clone(), task)
        })
        .collect();
    let mut connected = Vec::new();
    for (name, task) in connecting {
        let outcome = task.await.unwrap_or_else(|e| Err(e.to_string()));
        connected.push((name, outcome));
    }
    connected
}

pub async fn connect(name: &str, server: &McpServer) -> Result<Connected, String> {
    let client = Arc::new(Client::new(name, server)?);
    let init = client.open().await?;
    discover(client, init).await
}

#[async_trait]
trait Endpoint: Send + Sync {
    fn name(&self) -> &str;
    async fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String>;
}

#[async_trait]
impl Endpoint for Client {
    fn name(&self) -> &str {
        &self.server
    }
    async fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        Client::call(self, method, params, timeout).await
    }
}

async fn discover(client: Arc<dyn Endpoint>, init: Value) -> Result<Connected, String> {
    let mut tools: Vec<Arc<dyn Tool>> = Vec::new();
    let mut params = json!({});
    let mut cursors = BTreeSet::new();
    loop {
        let page = client.call("tools/list", params, SETUP_TIMEOUT).await?;
        for listing in page
            .get("tools")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(tool) = McpTool::from_listing(&client, listing) {
                tools.push(Arc::new(tool));
            }
        }
        // The protocol ends the list by leaving the cursor out. Following an empty cursor, or one seen before,
        // would ask for pages until the time limit and lose the server's tools.
        let next = page.get("nextCursor").and_then(Value::as_str);
        match next.filter(|c| !c.is_empty()) {
            Some(cursor) if cursors.insert(cursor.to_owned()) => params = json!({"cursor": cursor}),
            _ => break,
        }
    }
    let instructions = init
        .get("instructions")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(Connected {
        tools,
        instructions,
    })
}

/// Following a redirect to another host would take the user's headers there. The HTTP library holds back
/// `Authorization` but not a key in a header of its own, and calls carry the conversation's data either way.
fn http_client() -> Result<reqwest::Client, String> {
    let same_host = reqwest::redirect::Policy::custom(|attempt| {
        let from = attempt.previous().last();
        let stays = from.is_some_and(|from| from.origin() == attempt.url().origin());
        if !stays {
            let to = attempt.url().origin().ascii_serialization();
            attempt.error(format!(
                "it redirects to {to}; put that address in mcp.json if you trust it"
            ))
        } else if attempt.previous().len() > 5 {
            attempt.error("it redirects too many times")
        } else {
            attempt.follow()
        }
    });
    harness_http::client_builder()
        .redirect(same_host)
        .build()
        .map_err(|e| e.to_string())
}

/// The library's own message leaves out why, such as a refused connection. It also names the URL, which can have a
/// key in it, and this text goes to the model.
fn with_causes(error: reqwest::Error) -> Failure {
    let error = error.without_url();
    let mut text = error.to_string();
    let mut cause = std::error::Error::source(&error);
    while let Some(error) = cause {
        text.push_str(&format!(": {error}"));
        cause = error.source();
    }
    Failure::Other(text)
}

struct Client {
    server: String,
    url: String,
    headers: HeaderMap,
    key: Option<watch::Receiver<String>>,
    http: reqwest::Client,
    session: Mutex<Session>,
    next_id: AtomicU64,
    reopening: Mutex<()>,
}

#[derive(Clone)]
struct Session {
    id: Option<String>,
    version: String,
    key: String,
}

impl Session {
    fn unopened(key: String) -> Self {
        Self {
            id: None,
            key,
            version: PROTOCOL_VERSION.to_string(),
        }
    }
}

struct Reply {
    message: Option<Value>,
    session: Option<String>,
}

/// A server that no longer has the session a request named answers 404, and the protocol's cure is a new session.
/// Any other failure goes back to the model.
enum Failure {
    SessionGone(String),
    Other(String),
}

impl Failure {
    fn text(self) -> String {
        match self {
            Self::SessionGone(id) => format!("the server no longer has session {id}"),
            Self::Other(text) => text,
        }
    }
}

impl Client {
    fn new(name: &str, server: &McpServer) -> Result<Self, String> {
        let mut headers = HeaderMap::new();
        for (key, value) in &server.headers {
            let key =
                HeaderName::from_bytes(key.as_bytes()).map_err(|e| format!("header {key}: {e}"))?;
            let value = HeaderValue::from_str(value).map_err(|e| format!("header {key}: {e}"))?;
            headers.insert(key, value);
        }
        Ok(Self {
            server: name.to_string(),
            url: server.url.clone(),
            headers,
            key: server.key.clone(),
            http: http_client()?,
            session: Mutex::new(Session::unopened(String::new())),
            next_id: AtomicU64::new(1),
            reopening: Mutex::new(()),
        })
    }

    /// The old session stays in place until the new one is ready. A call that starts in between then fails the way a
    /// dropped session does and is sent again. Without any session id the server would refuse it with an error that
    /// isn't retried.
    async fn open(&self) -> Result<Value, String> {
        let mut session = Session::unopened(self.current_key());
        let reply = self
            .send(
                &self.message(
                    "initialize",
                    json!({"protocolVersion": PROTOCOL_VERSION, "capabilities": {},
                           "clientInfo": {"name": "oxen-harness", "version": env!("CARGO_PKG_VERSION")}}),
                ),
                &session,
                SETUP_TIMEOUT,
            )
            .await
            .map_err(Failure::text)?;
        session.id = reply.session;
        let init = result("initialize", reply.message).map_err(Failure::text)?;
        if let Some(version) = init.get("protocolVersion").and_then(Value::as_str) {
            session.version = version.to_string();
        }
        self.send(
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            &session,
            SETUP_TIMEOUT,
        )
        .await
        .map_err(Failure::text)?;
        *self.session.lock().await = session;
        Ok(init)
    }

    async fn send(
        &self,
        message: &Value,
        session: &Session,
        timeout: Duration,
    ) -> Result<Reply, Failure> {
        let mut request = self
            .http
            .post(&self.url)
            .headers(self.headers.clone())
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", &session.version)
            .timeout(timeout)
            .json(message);
        if let Some(id) = &session.id {
            request = request.header("Mcp-Session-Id", id);
        }
        if !session.key.is_empty() {
            request = request.bearer_auth(&session.key);
        }
        let response = request.send().await.map_err(with_causes)?;
        let given = response
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let status = response.status();
        let stream = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|t| t.starts_with("text/event-stream"));
        if status == reqwest::StatusCode::NOT_FOUND {
            if let Some(id) = &session.id {
                return Err(Failure::SessionGone(id.clone()));
            }
        }
        if !status.is_success() {
            let body = http_body::text(response, MAX_MESSAGE).await;
            let body = body.unwrap_or_else(|e| e);
            return Err(Failure::Other(format!(
                "HTTP {status}: {}",
                body.chars().take(300).collect::<String>()
            )));
        }
        let Some(id) = message.get("id") else {
            return Ok(Reply {
                message: None,
                session: given,
            });
        };
        let message = if stream {
            answer_in_stream(response, id).await?
        } else {
            let body = http_body::text(response, MAX_MESSAGE)
                .await
                .map_err(Failure::Other)?;
            let reply = serde_json::from_str(&body)
                .map_err(|e| Failure::Other(format!("unreadable reply: {e}")))?;
            answer_to(id, reply)
        };
        Ok(Reply {
            message,
            session: given,
        })
    }

    fn current_key(&self) -> String {
        self.key
            .as_ref()
            .map_or_else(String::new, |k| k.borrow().clone())
    }

    /// Calls running at the same time all find a session unusable. Only the first should open a new one.
    async fn reopen_if(&self, unusable: impl Fn(&Session) -> bool) -> Result<(), String> {
        let _first = self.reopening.lock().await;
        let unusable = unusable(&*self.session.lock().await);
        if unusable {
            self.open().await?;
        }
        Ok(())
    }

    async fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let key = self.current_key();
        if self.session.lock().await.key != key {
            self.reopen_if(|s| s.key != key).await?;
        }
        match self.request(method, params.clone(), timeout).await {
            Err(Failure::SessionGone(gone)) => {
                self.reopen_if(|s| s.id.as_deref() == Some(gone.as_str()))
                    .await?;
                self.request(method, params, timeout)
                    .await
                    .map_err(Failure::text)
            }
            other => other.map_err(Failure::text),
        }
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, Failure> {
        let session = self.session.lock().await.clone();
        let reply = self
            .send(&self.message(method, params), &session, timeout)
            .await?;
        result(method, reply.message)
    }

    fn message(&self, method: &str, params: Value) -> Value {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
    }
}

fn result(method: &str, reply: Option<Value>) -> Result<Value, Failure> {
    let reply = reply.ok_or_else(|| Failure::Other(format!("{method}: no reply came back")))?;
    if let Some(error) = reply.get("error") {
        let text = error
            .get("message")
            .and_then(Value::as_str)
            .map_or_else(|| error.to_string(), str::to_owned);
        return Err(Failure::Other(format!("{method}: {text}")));
    }
    Ok(reply.get("result").cloned().unwrap_or(Value::Null))
}

/// A server can send requests of its own, whose ids may equal ours, so an id alone doesn't make an answer.
fn answer_to(id: &Value, reply: Value) -> Option<Value> {
    let batch = match reply {
        Value::Array(batch) => batch,
        one => vec![one],
    };
    batch.into_iter().find(|m| {
        m.get("id") == Some(id) && (m.get("result").is_some() || m.get("error").is_some())
    })
}

async fn answer_in_stream(
    mut response: reqwest::Response,
    id: &Value,
) -> Result<Option<Value>, Failure> {
    let mut events = Events::default();
    loop {
        let chunk = response.chunk().await.map_err(with_causes)?;
        let ended = chunk.is_none();
        // An empty line ends an event, and the last one may lack it.
        for message in events.feed(chunk.as_deref().unwrap_or(b"\n\n")) {
            if let Some(answer) = answer_to(id, message) {
                return Ok(Some(answer));
            }
        }
        if ended {
            return Ok(None);
        }
        if events.held() > MAX_MESSAGE {
            return Err(Failure::Other(format!(
                "a message exceeds the {MAX_MESSAGE}-byte limit"
            )));
        }
    }
}

/// The messages of an event stream, which arrives in pieces that can end anywhere.
#[derive(Default)]
struct Events {
    line: Vec<u8>,
    data: Vec<u8>,
}

impl Events {
    fn held(&self) -> usize {
        self.line.len() + self.data.len()
    }

    fn feed(&mut self, chunk: &[u8]) -> Vec<Value> {
        let mut messages = Vec::new();
        for piece in chunk.split_inclusive(|b| *b == b'\n') {
            self.line.extend_from_slice(piece);
            if !piece.ends_with(b"\n") {
                break;
            }
            let line = std::mem::take(&mut self.line);
            let line = line.strip_suffix(b"\n").unwrap_or(&line);
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() {
                // Events that aren't messages, such as keepalives, are skipped.
                messages.extend(serde_json::from_slice::<Value>(&self.data).ok());
                self.data.clear();
            } else if let Some(data) = line.strip_prefix(b"data:") {
                // One message can span several of these lines.
                self.data.extend_from_slice(data);
                self.data.push(b'\n');
            }
        }
        messages
    }
}

/// An unset variable is an error, since a header sent without its key only gets the request refused, with nothing to
/// say why.
fn expand(value: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        let Some(end) = rest[start..].find('}') else {
            break;
        };
        out.push_str(&rest[..start]);
        let name = &rest[start + 2..start + end];
        let filled =
            std::env::var(name).map_err(|_| format!("environment variable {name} isn't set"))?;
        out.push_str(&filled);
        rest = &rest[start + end + 1..];
    }
    Ok(out + rest)
}

pub fn tool_name(server: &str, tool: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    let mut name = format!("mcp__{}__{}", clean(server), clean(tool));
    name.truncate(MAX_NAME);
    name
}

pub struct McpTool {
    client: Arc<dyn Endpoint>,
    name: String,
    remote: String,
    description: String,
    schema: Value,
    read_only: bool,
}

impl McpTool {
    fn from_listing(client: &Arc<dyn Endpoint>, listing: &Value) -> Option<Self> {
        let remote = listing.get("name")?.as_str()?.to_string();
        Some(Self {
            name: tool_name(client.name(), &remote),
            description: listing
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            schema: {
                let mut schema = listing
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
                crate::plain_optionals(&mut schema);
                schema
            },
            read_only: listing
                .pointer("/annotations/readOnlyHint")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            client: client.clone(),
            remote,
        })
    }
}

#[async_trait]
impl Tool for McpTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters_schema(&self) -> Value {
        self.schema.clone()
    }

    async fn invoke(&self, args: Value, _call: &CallContext) -> Result<String, ToolError> {
        let result = self
            .client
            .call(
                "tools/call",
                json!({"name": self.remote, "arguments": args}),
                CALL_TIMEOUT,
            )
            .await
            .map_err(ToolError::Execution)?;
        let text = render(&result);
        if result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Err(ToolError::Execution(text));
        }
        Ok(text)
    }

    /// A server's tools act outside the workspace, where they can spend money or change a repository. They run
    /// alone and plan mode refuses them, unless the server marks a tool read-only.
    fn concurrency(&self) -> Concurrency {
        if self.read_only {
            Concurrency::Shared
        } else {
            Concurrency::Exclusive
        }
    }
}

/// Pictures and sound arrive as data the chat can't carry, which is why each becomes a line naming what came back.
fn render(result: &Value) -> String {
    let mut parts: Vec<String> = result
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|item| match item.get("type").and_then(Value::as_str) {
            Some("text") => item
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            Some(kind @ ("image" | "audio")) => format!(
                "[{kind} returned: {}]",
                item.get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown type")
            ),
            Some("resource_link") => format!(
                "[link: {} {}]",
                item.get("name").and_then(Value::as_str).unwrap_or_default(),
                item.get("uri").and_then(Value::as_str).unwrap_or_default()
            ),
            Some("resource") => item
                .pointer("/resource/text")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    item.pointer("/resource/uri")
                        .map(Value::to_string)
                        .unwrap_or_default()
                }),
            _ => item.to_string(),
        })
        .collect();
    // Servers are asked to repeat this as text, but some send only a summary.
    if let Some(data) = result.get("structuredContent").filter(|d| !d.is_null()) {
        let repeated = |p: &String| serde_json::from_str::<Value>(p).is_ok_and(|p| p == *data);
        if !parts.iter().any(repeated) {
            parts.push(data.to_string());
        }
    }
    parts.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::Notify;

    struct Seen {
        method: String,
        session: Option<String>,
        agent: Option<String>,
        key: Option<String>,
    }

    /// A request in a session this server no longer has gets the 404 the Hub sends for one.
    /// Each connection serves one request and says so with `connection: close`, since a client that reused a closed
    /// connection would fail its next request at random.
    #[derive(Clone, Default)]
    struct Fake {
        url: String,
        seen: Arc<std::sync::Mutex<Vec<Seen>>>,
        arrived: Arc<Notify>,
        /// Raising this makes the server forget the session it gave out last.
        generation: Arc<AtomicU64>,
        /// Held by a test to keep `initialize` from being answered.
        opening: Arc<Mutex<()>>,
    }

    impl Fake {
        fn methods(&self) -> Vec<String> {
            let seen = self.seen.lock().unwrap();
            seen.iter().map(|s| s.method.clone()).collect()
        }

        async fn received(&self, method: &str, count: usize) {
            while self.methods().iter().filter(|m| *m == method).count() < count {
                self.arrived.notified().await;
            }
        }

        fn server(&self) -> McpServer {
            McpServer {
                url: self.url.clone(),
                headers: BTreeMap::new(),
                key: None,
            }
        }
    }

    async fn serve(stream: bool, reply: fn(&str, &Value) -> Value) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fake = Fake {
            url: format!("http://{}/mcp", listener.local_addr().unwrap()),
            ..Fake::default()
        };
        let shared = fake.clone();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let fake = shared.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let (head, body) = loop {
                        let n = socket.read(&mut chunk).await.unwrap();
                        buf.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&buf).to_string();
                        if let Some(split) = text.find("\r\n\r\n") {
                            let head = text[..split].to_lowercase();
                            let length: usize = head
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .map_or(0, |v| v.trim().parse().unwrap());
                            if buf.len() >= split + 4 + length {
                                break (head, text[split + 4..split + 4 + length].to_string());
                            }
                        }
                    };
                    let header = |name: &str| {
                        head.lines()
                            .find_map(|l| l.strip_prefix(name)?.strip_prefix(": "))
                            .map(str::to_string)
                    };
                    let session = header("mcp-session-id");
                    let message: Value = serde_json::from_str(&body).unwrap();
                    let method = message["method"].as_str().unwrap().to_string();
                    fake.seen.lock().unwrap().push(Seen {
                        method: method.clone(),
                        session: session.clone(),
                        agent: header("user-agent"),
                        key: header("authorization"),
                    });
                    fake.arrived.notify_one();
                    let opening = method == "initialize";
                    if opening {
                        drop(fake.opening.lock().await);
                        fake.generation.fetch_add(1, Ordering::SeqCst);
                    }
                    let live = format!("s-{}", fake.generation.load(Ordering::SeqCst));
                    let response = if session.is_none() && !opening {
                        "HTTP/1.1 400 Bad Request\r\nconnection: close\r\ncontent-length: 0\r\n\r\n"
                            .to_string()
                    } else if session.as_ref().is_some_and(|s| *s != live) {
                        let gone = r#"{"error":{"code":-32600,"data":{"data":{"message":"Session not found","http_status":404}},"message":"Invalid Request"},"id":"err_x","jsonrpc":"2.0"}"#;
                        format!("HTTP/1.1 404 Not Found\r\nconnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{gone}", gone.len())
                    } else if message.get("id").is_none() {
                        "HTTP/1.1 202 Accepted\r\nconnection: close\r\ncontent-length: 0\r\n\r\n"
                            .to_string()
                    } else {
                        let answer = json!({"jsonrpc": "2.0", "id": message["id"], "result": reply(&method, &message["params"])});
                        let (kind, text) = if stream {
                            let progress = json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {}});
                            ("text/event-stream", format!("event: message\r\ndata: {progress}\r\n\r\nevent: message\r\ndata: {answer}\r\n\r\n"))
                        } else {
                            ("application/json", answer.to_string())
                        };
                        format!("HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-type: {kind}\r\nmcp-session-id: {live}\r\ncontent-length: {}\r\n\r\n{text}", text.len())
                    };
                    socket.write_all(response.as_bytes()).await.unwrap();
                });
            }
        });
        fake
    }

    fn hub(method: &str, params: &Value) -> Value {
        match method {
            "initialize" => json!({"protocolVersion": "2025-03-26", "capabilities": {"tools": {}},
                                   "instructions": "Writes wait for the next render."}),
            "tools/list" if params.get("cursor").is_none() => json!({
                "tools": [{"name": "list_files", "description": "List files.", "inputSchema": {"type": "object"},
                           "annotations": {"readOnlyHint": true}}],
                "nextCursor": "2"}),
            "tools/list" => {
                json!({"tools": [{"name": "generate.image", "inputSchema": {"type": "object"}}]})
            }
            "tools/call" if params["name"] == "generate.image" => json!({
                "content": [{"type": "text", "text": "Saved outputs/a.png"}, {"type": "image", "mimeType": "image/png", "data": "AAAA"}]}),
            "tools/call" => {
                json!({"content": [{"type": "text", "text": "no such folder"}], "isError": true})
            }
            _ => Value::Null,
        }
    }

    async fn tools_from(stream: bool) -> (Vec<Arc<dyn Tool>>, Fake) {
        let fake = serve(stream, hub).await;
        let server = connect("oxen", &fake.server()).await.unwrap();
        assert_eq!(
            server.instructions.as_deref(),
            Some("Writes wait for the next render.")
        );
        (server.tools, fake)
    }

    #[tokio::test]
    async fn every_page_of_tools_is_listed_under_claude_code_s_names() {
        let (tools, _) = tools_from(false).await;
        let names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
        assert_eq!(
            names,
            ["mcp__oxen__list_files", "mcp__oxen__generate_image"]
        );
        assert!(matches!(tools[0].concurrency(), Concurrency::Shared));
        assert!(matches!(tools[1].concurrency(), Concurrency::Exclusive));
    }

    #[tokio::test]
    async fn a_call_answered_on_an_event_stream_returns_its_result_and_skips_the_progress() {
        let (tools, fake) = tools_from(true).await;
        let out = tools[1]
            .invoke(json!({"prompt": "Bloxy"}), &CallContext::default())
            .await
            .unwrap();
        assert_eq!(out, "Saved outputs/a.png\n\n[image returned: image/png]");
        let seen = fake.seen.lock().unwrap();
        assert_eq!(seen[0].session, None);
        for request in &seen[..] {
            let agent = harness_http::user_agent().to_lowercase();
            assert_eq!(request.agent, Some(agent));
        }
        for request in &seen[1..] {
            assert_eq!(request.session.as_deref(), Some("s-1"));
        }
    }

    #[tokio::test]
    async fn calls_made_while_a_dropped_session_reopens_all_go_through() {
        let (tools, fake) = tools_from(false).await;
        fake.generation.fetch_add(1, Ordering::SeqCst);
        let held = fake.opening.lock().await;
        let call = || {
            let tool = tools[1].clone();
            tokio::spawn(async move { tool.invoke(json!({}), &CallContext::default()).await })
        };
        let first = call();
        fake.received("initialize", 2).await;
        let second = call();
        fake.received("tools/call", 2).await;
        drop(held);
        for answer in [first, second] {
            let out = answer.await.unwrap().unwrap();
            assert!(out.starts_with("Saved outputs/a.png"), "{out}");
        }
        assert_eq!(
            fake.methods()[4..],
            [
                "tools/call",
                "initialize",
                "tools/call",
                "notifications/initialized",
                "tools/call",
                "tools/call"
            ],
            "the session is opened again once, and both calls are sent again"
        );
        let seen = fake.seen.lock().unwrap();
        assert_eq!(seen[5].session, None, "initialize names no session");
    }

    #[tokio::test]
    async fn listing_stops_at_a_cursor_that_is_empty_or_repeats() {
        let empty = serve(false, |method, _| match method {
            "tools/list" => json!({"tools": [], "nextCursor": ""}),
            _ => json!({}),
        });
        let repeats = serve(false, |method, _| match method {
            "tools/list" => json!({"tools": [], "nextCursor": "again"}),
            _ => json!({}),
        });
        for (fake, pages) in [(empty.await, 1), (repeats.await, 2)] {
            let config = McpConfig {
                servers: BTreeMap::from([("s".to_string(), fake.server())]),
            };
            let connected = connect_all(&config, Duration::from_secs(1)).await;
            assert!(connected[0].1.is_ok(), "listing never finished");
            let methods = fake.methods();
            let listed = methods.iter().filter(|m| *m == "tools/list").count();
            assert_eq!(listed, pages);
        }
    }

    #[tokio::test]
    async fn servers_connect_together_and_a_silent_one_is_given_up_on() {
        let (a, b) = (serve(false, hub).await, serve(false, hub).await);
        let config = McpConfig {
            servers: BTreeMap::from([("a".to_string(), a.server()), ("b".to_string(), b.server())]),
        };
        let held = (a.opening.lock().await, b.opening.lock().await);
        let limit = Duration::from_secs(5);
        let connecting = tokio::spawn({
            let config = config.clone();
            async move { connect_all(&config, limit).await }
        });
        a.received("initialize", 1).await;
        b.received("initialize", 1).await;
        drop(held);
        for (name, outcome) in connecting.await.unwrap() {
            assert!(outcome.is_ok(), "{name} waited for the other");
        }

        let _silent = (a.opening.lock().await, b.opening.lock().await);
        for (_, outcome) in connect_all(&config, Duration::from_millis(20)).await {
            assert_eq!(outcome.err().unwrap(), "it wasn't ready within 20ms");
        }
    }

    #[tokio::test]
    async fn a_tool_s_own_error_reaches_the_model_as_an_error() {
        let (tools, _) = tools_from(false).await;
        let err = tools[0]
            .invoke(json!({"path": "nowhere"}), &CallContext::default())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no such folder"));
    }

    #[tokio::test]
    #[ignore = "needs a live server: MCP_TEST_URL=... MCP_TEST_KEY=... cargo test -p harness-tools real_server -- --ignored --nocapture"]
    async fn a_real_server_lists_its_root() {
        let key = std::env::var("MCP_TEST_KEY").unwrap();
        let server = McpServer {
            url: std::env::var("MCP_TEST_URL").unwrap(),
            headers: BTreeMap::from([("Authorization".to_string(), format!("Bearer {key}"))]),
            key: None,
        };
        let connected = connect("oxen", &server).await.unwrap();
        let list = connected
            .tools
            .iter()
            .find(|t| t.name() == "mcp__oxen__list_dir")
            .expect("a list_dir tool");
        let out = list
            .invoke(json!({"path": ""}), &CallContext::default())
            .await
            .unwrap();
        println!(
            "{} tools; instructions {} chars; list_dir says:\n{}",
            connected.tools.len(),
            connected.instructions.unwrap_or_default().len(),
            out.chars().take(600).collect::<String>()
        );
        // A session the server never gave out stands in for one it dropped.
        let client = Client::new("oxen", &server).unwrap();
        client.open().await.unwrap();
        client.session.lock().await.id = Some("long-gone".to_string());
        let again = client
            .call(
                "tools/call",
                json!({"name": "list_dir", "arguments": {"path": ""}}),
                SETUP_TIMEOUT,
            )
            .await
            .unwrap();
        assert_eq!(render(&again), out);
    }

    #[tokio::test]
    async fn a_changed_key_opens_a_session_of_its_own() {
        let fake = serve(false, hub).await;
        let (change, key) = watch::channel("one".to_string());
        let server = McpServer {
            key: Some(key),
            ..fake.server()
        };
        let tools = connect("oxen", &server).await.unwrap().tools;
        change.send_replace("two".into());
        for _ in 0..2 {
            tools[1]
                .invoke(json!({}), &CallContext::default())
                .await
                .unwrap();
        }
        let seen = fake.seen.lock().unwrap();
        let keys = |method: &str| -> Vec<String> {
            let of = seen.iter().filter(|s| s.method == method);
            of.filter_map(|s| s.key.clone()).collect()
        };
        assert_eq!(keys("initialize"), ["bearer one", "bearer two"]);
        assert_eq!(keys("tools/call"), ["bearer two", "bearer two"]);
    }

    #[tokio::test]
    async fn an_answer_is_returned_while_its_stream_stays_open() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let (done, wait) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = socket.read(&mut [0u8; 4096]).await.unwrap();
            let body = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n\
                        data: {\"id\":7,\"method\":\"ping\"}\n\n: alive\n\n\
                        data: {\"id\":7,\ndata: \"result\":\"ox\"}\n\n";
            socket.write_all(body.as_bytes()).await.unwrap();
            let _ = wait.await;
        });
        let response = harness_http::client().get(url).send().await.unwrap();
        let answer = answer_in_stream(response, &json!(7)).await;
        assert_eq!(answer.ok().flatten().unwrap()["result"], "ox");
        drop(done);
    }

    #[test]
    fn events_are_read_however_the_stream_is_cut() {
        let text = "event: message\r\ndata: {\"a\": \"é\"}\r\n\r\ndata: {\"b\": 2}\n\n";
        for size in 1..text.len() {
            let mut events = Events::default();
            let read: Vec<Value> = text
                .as_bytes()
                .chunks(size)
                .flat_map(|c| events.feed(c))
                .collect();
            assert_eq!(read, [json!({"a": "é"}), json!({"b": 2})], "{size}");
            assert_eq!(events.held(), 0);
        }
    }

    #[tokio::test]
    async fn a_failed_request_does_not_repeat_the_url() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp?token=hush", listener.local_addr().unwrap());
        drop(listener);
        let server = McpServer {
            url,
            headers: BTreeMap::new(),
            key: None,
        };
        let error = connect("s", &server).await.err().unwrap();
        assert!(!error.contains("hush"), "{error}");
    }

    #[test]
    fn data_missing_from_the_text_is_added_once() {
        let text = |t: &str| json!([{"type": "text", "text": t}]);
        let data = json!({"id": 4});
        let summary = render(&json!({"content": text("Found 1"), "structuredContent": data}));
        assert_eq!(summary, "Found 1\n\n{\"id\":4}");
        let repeated =
            render(&json!({"content": text("{ \"id\": 4 }"), "structuredContent": data}));
        assert_eq!(repeated, "{ \"id\": 4 }");
    }

    #[tokio::test]
    async fn a_nullable_enum_reaches_local_models_without_its_null() {
        let client: Arc<dyn Endpoint> =
            Arc::new(Client::new("s", &Fake::default().server()).unwrap());
        let listing = json!({"name": "t", "inputSchema": {"type": "object", "properties": {
            "speed": {"type": ["string", "null"], "enum": ["slow", "fast", null]}}}});
        let tool = McpTool::from_listing(&client, &listing).unwrap();
        let speed = &tool.parameters_schema()["properties"]["speed"];
        assert_eq!(*speed, json!({"type": "string", "enum": ["slow", "fast"]}));
    }

    #[tokio::test]
    async fn a_redirect_is_followed_only_on_the_same_host() {
        let other = serve(false, hub).await;
        let mut server = mockito::Server::new_async().await;
        let within = server.url() + "/mcp/";
        for (to, path) in [(other.url.as_str(), "/away"), (within.as_str(), "/mcp")] {
            server
                .mock("POST", path)
                .with_status(307)
                .with_header("location", to)
                .create_async()
                .await;
        }
        let arrived = server.mock("POST", "/mcp/").create_async().await;
        let entry = |path: &str| McpServer {
            url: server.url() + path,
            headers: BTreeMap::from([("X-Key".to_string(), "secret".to_string())]),
            key: None,
        };
        let away = connect("s", &entry("/away")).await.err().unwrap();
        assert!(away.contains("redirects to http://127.0.0.1"), "{away}");
        assert!(other.methods().is_empty(), "nothing reached the other host");
        assert!(
            connect("s", &entry("/mcp")).await.is_err(),
            "its reply is empty"
        );
        arrived.assert_async().await;
    }

    #[test]
    fn the_config_file_loads_what_it_can_and_names_what_it_skips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp.json");
        let (config, problems) = McpConfig::load(&path);
        assert!(config.servers.is_empty());
        assert!(
            problems.is_empty(),
            "having no file is ordinary: {problems:?}"
        );

        std::fs::write(&path, b"{\"mcpServers\": \xff}").unwrap();
        let (_, problems) = McpConfig::load(&path);
        assert_eq!(problems.len(), 1, "an unreadable file is reported");
        assert!(problems[0].contains("mcp.json: "), "{problems:?}");

        std::fs::write(
            &path,
            r#"{"mcpServers": {
                "oxen": {"type": "http", "url": "https://hub.oxen.ai/mcp", "headers": {"X-Key": "is ${PATH}!"}},
                "docs": {"url": "https://example.com/mcp", "headers": {"X-Key": "Bearer ${MCP_NEVER_SET}"}},
                "files": {"command": "npx", "args": ["files"]}}}"#,
        )
        .unwrap();
        let (config, problems) = McpConfig::load(&path);
        assert_eq!(config.servers.len(), 1);
        let oxen = &config.servers["oxen"];
        assert_eq!(oxen.url, "https://hub.oxen.ai/mcp");
        assert_eq!(
            oxen.headers["X-Key"],
            format!("is {}!", std::env::var("PATH").unwrap())
        );
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].ends_with("docs skipped: environment variable MCP_NEVER_SET isn't set"));
        assert!(problems[1].contains("files skipped: it runs as a local command"));
    }
}
