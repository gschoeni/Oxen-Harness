//! A dedicated process per MCP server per chat. Serialize requests so that
//! cancellation or a truncated frame can never deliver a reply to the next call.
use super::{discover, Connected, Endpoint, MAX_MESSAGE, PROTOCOL_VERSION};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::Mutex,
};

struct Pipes {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next: u64,
}

impl Drop for Pipes {
    fn drop(&mut self) {
        // kill_on_drop covers the direct child. Its helpers may hold the pipes open.
        match self.child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => {}
            Err(e) => eprintln!("checking MCP process: {e}"),
        }
        #[cfg(unix)]
        if let Some(pid) = self.child.id().and_then(|p| i32::try_from(p).ok()) {
            if let Err(e) = crate::tasks::kill_process_group(pid) {
                eprintln!("stopping MCP process group: {e}");
            }
        }
    }
}

impl Pipes {
    async fn write(&mut self, v: Value) -> Result<(), String> {
        let mut frame = serde_json::to_vec(&v).map_err(|e| e.to_string())?;
        frame.push(b'\n');
        self.stdin
            .write_all(&frame)
            .await
            .map_err(|e| format!("writing MCP request: {e}"))
    }
    async fn exchange(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next += 1;
        let id = self.next;
        self.write(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        let mut bytes = Vec::new();
        loop {
            bytes.clear();
            let n = (&mut self.stdout)
                .take(MAX_MESSAGE as u64 + 1)
                .read_until(b'\n', &mut bytes)
                .await
                .map_err(|e| format!("reading MCP reply: {e}"))?;
            if n == 0 {
                return Err(format!("MCP server exited during {method}"));
            }
            if n > MAX_MESSAGE {
                return Err("MCP record too large".into());
            }
            let reply: Value =
                serde_json::from_slice(&bytes).map_err(|e| format!("invalid MCP reply: {e}"))?;
            if let Some(request) = reply.get("method") {
                if let Some(key) = reply.get("id") {
                    let mut response = json!({"jsonrpc":"2.0","id":key});
                    if request == "ping" {
                        response["result"] = json!({})
                    } else {
                        response["error"] =
                            json!({"code":-32601,"message":"unsupported MCP method"})
                    }
                    self.write(response).await?;
                }
                continue;
            }
            if reply["id"] != id {
                return Err("unexpected MCP response ID".into());
            }
            return Ok(reply);
        }
    }
}
struct Process {
    name: String,
    pipes: Mutex<Option<Pipes>>,
}

#[async_trait]
impl Endpoint for Process {
    fn name(&self) -> &str {
        &self.name
    }
    async fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let mut guard = self.pipes.lock().await;
        // An interrupted exchange discards the transport, including any partial write.
        let mut pipes = guard.take().ok_or("MCP connection closed")?;
        let reply = tokio::time::timeout(timeout, pipes.exchange(method, params))
            .await
            .map_err(|_| format!("MCP {method} timed out"))??;
        *guard = Some(pipes);
        super::result(method, Some(reply)).map_err(super::Failure::text)
    }
}

pub async fn connect_stdio(
    name: &str,
    root: &Path,
    command: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
) -> Result<Connected, String> {
    let mut cmd = Command::new(command);
    cmd.current_dir(root).args(args).env_clear();
    // Do not silently pass the harness API key or other client credentials to helpers.
    for key in [
        "PATH",
        "HOME",
        "USER",
        "LANG",
        "TMPDIR",
        "TEMP",
        "TMP",
        "SYSTEMROOT",
        "USERPROFILE",
        "PATHEXT",
    ] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("starting MCP process: {e}"))?;
    let stdin = child.stdin.take().ok_or("missing MCP stdin")?;
    let stdout = BufReader::new(child.stdout.take().ok_or("missing MCP stdout")?);
    let mut pipes = Pipes {
        child,
        stdin,
        stdout,
        next: 0,
    };
    let reply = pipes
        .exchange(
            "initialize",
            json!({"protocolVersion":PROTOCOL_VERSION,"capabilities":{},
        "clientInfo":{"name":"oxen-harness","version":env!("CARGO_PKG_VERSION")}}),
        )
        .await?;
    let init = super::result("initialize", Some(reply)).map_err(super::Failure::text)?;
    pipes
        .write(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
        .await?;
    discover(
        Arc::new(Process {
            name: name.to_owned(),
            pipes: Mutex::new(Some(pipes)),
        }),
        init,
    )
    .await
}
