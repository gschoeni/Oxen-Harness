//! Client-supplied MCP servers live only for the owning session.
use harness_tools::mcp::{self, Connected, McpServer};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
    time::Duration,
};

#[derive(Deserialize)]
struct Pair {
    name: String,
    value: String,
}
fn pairs(values: Vec<Pair>) -> BTreeMap<String, String> {
    values.into_iter().map(|p| (p.name, p.value)).collect()
}
#[derive(Deserialize)]
struct Server {
    name: String,
    #[serde(rename = "type", default)]
    transport: Option<String>,
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: Vec<Pair>,
    url: Option<String>,
    #[serde(default)]
    headers: Vec<Pair>,
}

pub async fn connect(root: &Path, servers: Option<&Value>) -> Result<Vec<Connected>, String> {
    let Some(servers) = servers else {
        return Ok(vec![]);
    };
    let servers: Vec<Server> =
        serde_json::from_value(servers.clone()).map_err(|_| "invalid MCP server settings")?;
    let mut seen = HashSet::new();
    let mut results = Vec::new();
    for server in servers {
        let name = &server.name;
        if name.trim().is_empty() || !seen.insert(name.clone()) {
            return Err("empty or duplicate MCP server name".into());
        }
        let setup = async {
            match (server.transport.as_deref(), server.url, server.command) {
                (Some("http"), Some(url), None) => {
                    let config = McpServer {
                        url,
                        headers: pairs(server.headers),
                        key: None,
                    };
                    mcp::connect(name, &config).await
                }
                (None | Some("stdio"), None, Some(cmd)) => {
                    mcp::connect_stdio(name, root, &cmd, &server.args, &pairs(server.env)).await
                }
                _ => Err("expected a stdio command or HTTP URL".into()),
            }
        };
        results.push(
            tokio::time::timeout(Duration::from_secs(15), setup)
                .await
                .map_err(|_| format!("MCP server {name} timed out"))?
                .map_err(|e| format!("connecting MCP server {name}: {e}"))?,
        );
    }
    Ok(results)
}
