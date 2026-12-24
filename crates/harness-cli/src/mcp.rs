//! MCP servers for the terminal host.
//!
//! Servers come from the user's own `~/.oxen-harness/mcp.json`. One on the Oxen Hub the harness already talks to is
//! sent the user's Hub key when its entry names no `Authorization` header. The Hub's own MCP needs only its URL.
//! What each server says about itself goes into the system prompt.

use std::sync::OnceLock;
use std::time::Duration;

use harness_tools::mcp::{connect_all, same_origin, McpConfig};
use harness_tools::ToolRegistry;

const CONNECT_LIMIT: Duration = Duration::from_secs(10);

static PROMPT: OnceLock<String> = OnceLock::new();

/// Connects every configured server and registers its tools, saying on stderr what came up and what didn't. The
/// first prompt waits for this, because the model is given its tools with the first message.
pub(crate) async fn connect(hub_base_url: &str, tools: &mut ToolRegistry) {
    let Some(dir) = harness_config::paths::base_dir_unchecked() else {
        return;
    };
    let (mut config, problems) = McpConfig::load(&dir.join("mcp.json"));
    for problem in problems {
        eprintln!("note: MCP config {problem}");
    }
    if config.servers.is_empty() {
        return;
    }
    let key = harness_runtime::connection::effective_api_key(hub_base_url);
    add_hub_key(&mut config, hub_base_url, &key);
    let names: Vec<&str> = config.servers.keys().map(String::as_str).collect();
    eprintln!("Connecting to MCP servers: {}", names.join(", "));
    let mut sections = String::new();
    for (name, outcome) in connect_all(&config, CONNECT_LIMIT).await {
        match outcome {
            Ok(server) => {
                let count = server.tools.len();
                let plural = if count == 1 { "" } else { "s" };
                eprintln!("MCP server {name}: {count} tool{plural}");
                for tool in server.tools {
                    tools.register(tool);
                }
                if let Some(text) = server.instructions.filter(|t| !t.trim().is_empty()) {
                    sections.push_str(&format!("\n\n## The `{name}` server\n\n{}", text.trim()));
                }
            }
            Err(e) => eprintln!("note: MCP server {name} is unavailable: {e}"),
        }
    }
    // Agents the model spawns copy this registry before the settings are applied to it again, and would otherwise
    // get the MCP tools the user turned off.
    harness_runtime::tools::load().apply(tools);
    if !sections.is_empty() {
        let _ = PROMPT.set(format!(
            "\n\n# Connected MCP servers\n\nTheir tools are named mcp__<server>__<tool>. What each server says about \
             itself:{sections}"
        ));
    }
}

pub(crate) fn prompt_section() -> &'static str {
    PROMPT.get().map_or("", String::as_str)
}

fn add_hub_key(config: &mut McpConfig, hub_base_url: &str, key: &str) {
    if key.is_empty() {
        return;
    }
    for server in config.servers.values_mut() {
        let named = server
            .headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("authorization"));
        if !named && same_origin(&server.url, hub_base_url) {
            server
                .headers
                .insert("Authorization".to_string(), format!("Bearer {key}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use harness_tools::mcp::McpServer;

    use super::*;

    #[test]
    fn the_hub_key_goes_only_to_the_hub() {
        let sent = |url: &str, hub: &str, headers: &[(&str, &str)]| {
            let headers = headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            let url = url.to_string();
            let mut config = McpConfig {
                servers: BTreeMap::from([("s".to_string(), McpServer { url, headers })]),
            };
            add_hub_key(&mut config, hub, "hub-key");
            config.servers["s"].headers.clone()
        };
        let hub = "https://hub.oxen.ai/api/ai";
        for (url, hub) in [
            ("https://hub.oxen.ai/mcp?project=me/clips", hub),
            ("https://HUB.oxen.ai:443/mcp", hub),
            ("http://localhost:3001/mcp", "http://localhost:3001/api/ai"),
        ] {
            assert_eq!(
                sent(url, hub, &[])["Authorization"],
                "Bearer hub-key",
                "{url}"
            );
        }
        for (url, hub) in [
            ("https://evil.example/mcp", hub),
            ("http://hub.oxen.ai:x@127.0.0.1:18719/mcp", hub),
            ("https://hub.oxen.ai:x@evil.example/mcp", hub),
            ("http://hub.oxen.ai/mcp", hub),
            ("https://hub.oxen.ai:8443/mcp", hub),
            ("http://localhost:3002/mcp", "http://localhost:3001/api/ai"),
            ("not a url", "not a url"),
        ] {
            assert!(sent(url, hub, &[]).is_empty(), "{url}");
        }
        let own = [("authorization", "Bearer mine")];
        assert_eq!(
            sent("https://hub.oxen.ai/mcp", hub, &own),
            BTreeMap::from([("authorization".to_string(), "Bearer mine".to_string())]),
            "the entry's own header wins"
        );
    }
}
