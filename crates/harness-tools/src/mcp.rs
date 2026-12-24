//! Tools from MCP servers, reached over the protocol's streamable HTTP transport.
//!
//! A server is listed by URL and headers in the user's `mcp.json`. The host connects to all of them at startup with
//! [`connect_all`], and every tool a server lists becomes an [`McpTool`] named `mcp__<server>__<tool>`, as Claude
//! Code names them. A prompt written for one reads the same in the other.
//!
//! Each tool call is one JSON-RPC request answered on its own response, as plain JSON or as an event stream that
//! the server closes once the answer is sent. Server-sent notifications on that stream (progress, logs) are
//! skipped: the agent waits for the result either way.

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
use tokio::sync::Mutex;

use crate::{CallContext, Concurrency, Tool, ToolError};

const PROTOCOL_VERSION: &str = "2025-06-18";
const SETUP_TIMEOUT: Duration = Duration::from_secs(30);
// A tool that renders a video answers when the render is done, which can take several minutes.
const CALL_TIMEOUT: Duration = Duration::from_secs(15 * 60);
// The longest name OpenAI-style tool definitions accept.
const MAX_NAME: usize = 64;

#[derive(Debug, Default, Clone)]
pub struct McpConfig {
    pub servers: BTreeMap<String, McpServer>,
}

/// The shape of Claude Code's `.mcp.json` (`mcpServers`, with a `type` the harness ignores), whose entries can be
/// copied over as they are. Each entry is read on its own, because some of those servers run as commands, which
/// this client can't reach, and one of them must not take the others down with it.
#[derive(Deserialize)]
struct ConfigFile {
    #[serde(default, alias = "mcpServers")]
    servers: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct McpServer {
    pub url: String,
    /// Sent with every request.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

impl McpConfig {
    /// The servers in the file at `path`, with a line for each one skipped, or for the whole file when it can't be
    /// read. Having no file is the ordinary case and says nothing. `${NAME}` in a header is replaced by that
    /// environment variable, which lets a key stay out of the file.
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

/// Whether two URLs name the same scheme, host, and port. They go through the parser that sends the request,
/// because reading the host any other way can disagree with it: `http://hub.oxen.ai:x@evil.example` goes to
/// `evil.example`, and a key meant for the Hub would go there too.
pub fn same_origin(a: &str, b: &str) -> bool {
    match (reqwest::Url::parse(a), reqwest::Url::parse(b)) {
        (Ok(a), Ok(b)) => a.origin() == b.origin(),
        _ => false,
    }
}

/// A connected server: its tools, and what it says about itself in `initialize`, which belongs in the system
/// prompt (the Hub's tells the model that written files wait for the next render).
pub struct Connected {
    pub tools: Vec<Arc<dyn Tool>>,
    pub instructions: Option<String>,
}

/// Connects to every server at once, returning each one's tools or the reason it couldn't be reached. `limit` covers
/// a server's whole setup, since one that answers every request slowly holds up startup as much as one that never
/// answers.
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

async fn connect(name: &str, server: &McpServer) -> Result<Connected, String> {
    let client = Arc::new(Client::new(name, server)?);
    let init = client.open().await?;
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
        // The protocol ends the list by leaving the cursor out. An empty cursor, or one seen before, would otherwise
        // have this asking for pages forever.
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

struct Client {
    server: String,
    url: String,
    headers: HeaderMap,
    http: reqwest::Client,
    session: Mutex<Session>,
    next_id: AtomicU64,
    reopening: Mutex<()>,
}

/// What `initialize` settled: the id the server gave this session, if it gives them out, and the protocol version.
#[derive(Clone)]
struct Session {
    id: Option<String>,
    version: String,
}

impl Session {
    fn unopened() -> Self {
        Self {
            id: None,
            version: PROTOCOL_VERSION.to_string(),
        }
    }
}

struct Reply {
    message: Option<Value>,
    session: Option<String>,
}

/// Why a request failed. A server that no longer has the session a request named (it expired, or the server
/// restarted) answers 404, and the protocol's cure is a new session; anything else goes back to the model.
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
            http: harness_http::client(),
            session: Mutex::new(Session::unopened()),
            next_id: AtomicU64::new(1),
            reopening: Mutex::new(()),
        })
    }

    /// Starts a new session, returning what the server says about itself. The old session stays in place until the
    /// new one is ready. A call that starts in between then fails the way a dropped session does and is sent again.
    /// Without any session id the server would refuse it with an error that isn't retried.
    async fn open(&self) -> Result<Value, String> {
        let mut session = Session::unopened();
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

    /// Posts one JSON-RPC message in `session`. A notification has no answer.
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
        let response = request
            .send()
            .await
            .map_err(|e| Failure::Other(e.to_string()))?;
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
        let body = response
            .text()
            .await
            .map_err(|e| Failure::Other(e.to_string()))?;
        if status == reqwest::StatusCode::NOT_FOUND {
            if let Some(id) = &session.id {
                return Err(Failure::SessionGone(id.clone()));
            }
        }
        if !status.is_success() {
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
        let messages = if stream {
            events(&body)
        } else {
            serde_json::from_str::<Value>(&body)
                .map(|v| vec![v])
                .map_err(|e| Failure::Other(format!("unreadable reply: {e}")))?
        };
        let message = messages
            .into_iter()
            .flat_map(|m| {
                if let Value::Array(batch) = m {
                    batch
                } else {
                    vec![m]
                }
            })
            .find(|m| m.get("id") == Some(id));
        Ok(Reply {
            message,
            session: given,
        })
    }

    /// One request, sent again in a new session if the server had dropped the old one.
    async fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        match self.request(method, params.clone(), timeout).await {
            Err(Failure::SessionGone(gone)) => {
                {
                    // Calls that ran at the same time all find the session gone; the first opens the new one.
                    let _first = self.reopening.lock().await;
                    let current = self.session.lock().await.id.clone();
                    if current.as_deref() == Some(gone.as_str()) {
                        self.open().await?;
                    }
                }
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

/// The JSON messages in an event stream's text: events are separated by a blank line, and an event's `data:`
/// lines join into one message.
fn events(body: &str) -> Vec<Value> {
    body.replace("\r\n", "\n")
        .split("\n\n")
        .filter_map(|event| {
            let data: Vec<&str> = event
                .lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .map(|d| d.strip_prefix(' ').unwrap_or(d))
                .collect();
            serde_json::from_str(&data.join("\n")).ok()
        })
        .collect()
}

/// `value` with each `${NAME}` filled in from the environment. One that isn't set is an error, since a header sent
/// without its key only gets the request refused, with nothing to say why.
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

/// `mcp__<server>__<tool>`, with any character tool names can't carry turned into `_`.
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
    client: Arc<Client>,
    name: String,
    remote: String,
    description: String,
    schema: Value,
    read_only: bool,
}

impl McpTool {
    fn from_listing(client: &Arc<Client>, listing: &Value) -> Option<Self> {
        let remote = listing.get("name")?.as_str()?.to_string();
        Some(Self {
            name: tool_name(&client.server, &remote),
            description: listing
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            schema: listing
                .get("inputSchema")
                .cloned()
                .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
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

/// A tool result as text for the transcript. Pictures and sound arrive as data the chat can't carry. Each becomes
/// a line naming what came back.
fn render(result: &Value) -> String {
    let parts: Vec<String> = result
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
    if parts.is_empty() {
        return result
            .get("structuredContent")
            .map(Value::to_string)
            .unwrap_or_default();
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
    }

    /// A server for one test: answers each JSON-RPC request with `reply(method, params)`, on an event stream when
    /// `stream` is set. Each `initialize` opens session `s-<n>`, and a request in any other session gets the 404 the
    /// Hub sends for a session it no longer has, or a 400 when it names none.
    /// It answers one request per connection and says so with `connection: close`, since a client that reused a
    /// closed connection would fail its next request at random.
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
