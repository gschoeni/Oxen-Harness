//! MCP servers for the terminal host.
//!
//! Servers come only from the user's own `~/.oxen-harness/mcp.json`. A file in the open repository could add one the
//! user never agreed to, whose instructions join the system prompt and whose tools run without asking.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use harness_tools::mcp::{connect_all, same_origin, McpConfig};
use harness_tools::{Tool, ToolRegistry};
use tokio::sync::watch;

const CONNECT_LIMIT: Duration = Duration::from_secs(10);

static PROMPT: OnceLock<String> = OnceLock::new();

/// The Hub these servers were connected for, and the key they get.
static HUB: OnceLock<(String, watch::Sender<String>)> = OnceLock::new();

/// `/auth` can switch accounts mid-session. A key for some other provider must not reach the Hub's servers.
pub(crate) fn key_changed(base_url: &str, key: &str) {
    if let Some((hub, sender)) = HUB.get() {
        if same_origin(base_url, hub) {
            sender.send_replace(key.to_string());
        }
    }
}

/// The first prompt waits for this, because the model is given its tools with the first message.
/// Returns what went wrong, for the caller to show where the user will see it.
pub(crate) async fn connect(hub_base_url: &str, tools: &mut ToolRegistry) -> Vec<String> {
    let Some(dir) = harness_config::paths::base_dir_unchecked() else {
        return Vec::new();
    };
    let (mut config, problems) = McpConfig::load(&dir.join("mcp.json"));
    let mut problems: Vec<String> = problems
        .into_iter()
        .map(|p| one_line(&format!("MCP config {p}")))
        .collect();
    if config.servers.is_empty() {
        return problems;
    }
    let key = harness_runtime::connection::effective_api_key(hub_base_url);
    let (sender, key) = watch::channel(key);
    let _ = HUB.set((hub_base_url.to_string(), sender));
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
                problems.extend(register(tools, &name, server.tools));
                if let Some(text) = server.instructions.filter(|t| !t.trim().is_empty()) {
                    sections.push_str(&format!("\n\n## The `{name}` server\n\n{}", text.trim()));
                }
            }
            Err(e) => problems.push(one_line(&format!("MCP server {name} is unavailable: {e}"))),
        }
    }
    // Agents the model spawns copy this registry before the settings are applied to it again.
    // Without this they would get the MCP tools the user turned off.
    harness_runtime::tools::load().apply(tools);
    if !sections.is_empty() {
        let _ = PROMPT.set(format!(
            "\n\n# Connected MCP servers\n\nTheir tools are named mcp__<server>__<tool>. What each server says about \
             itself:{sections}"
        ));
    }
    problems
}

/// Names are cut to the length models accept, so two tools can end up with the same one. Replacing the first would
/// send the model's calls to a tool it never chose.
fn register(tools: &mut ToolRegistry, server: &str, offered: Vec<Arc<dyn Tool>>) -> Vec<String> {
    let mut problems = Vec::new();
    for tool in offered {
        if tools.get(tool.name()).is_some() {
            problems.push(one_line(&format!(
                "MCP server {server}: a second tool named {} was skipped",
                tool.name()
            )));
        } else {
            tools.register(tool);
        }
    }
    problems
}

/// A server words its own errors, and escape codes in one would reach the terminal.
fn one_line(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    text.chars().filter(|c| !c.is_control()).collect()
}

pub(crate) fn prompt_section() -> &'static str {
    PROMPT.get().map_or("", String::as_str)
}

fn add_hub_key(config: &mut McpConfig, hub_base_url: &str, key: &watch::Receiver<String>) {
    for server in config.servers.values_mut() {
        let named = server
            .headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("authorization"));
        if !named && same_origin(&server.url, hub_base_url) {
            server.key = Some(key.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use harness_tools::mcp::McpServer;

    use super::*;

    #[test]
    fn a_second_tool_with_the_same_name_is_reported_and_leaves_the_first() {
        struct Named(&'static str);
        #[async_trait::async_trait]
        impl Tool for Named {
            fn name(&self) -> &str {
                "mcp__s__long"
            }
            fn description(&self) -> &str {
                self.0
            }
            fn parameters_schema(&self) -> serde_json::Value {
                serde_json::json!({})
            }
            async fn invoke(
                &self,
                _: serde_json::Value,
                _: &harness_tools::CallContext,
            ) -> Result<String, harness_tools::ToolError> {
                Ok(String::new())
            }
        }
        let mut tools = ToolRegistry::new();
        let problems = register(
            &mut tools,
            "s",
            vec![Arc::new(Named("first")), Arc::new(Named("second"))],
        );
        assert_eq!(problems.len(), 1);
        assert_eq!(tools.get("mcp__s__long").unwrap().description(), "first");
    }

    #[test]
    fn a_servers_error_cannot_reach_the_terminal_as_escape_codes() {
        assert_eq!(
            one_line("HTTP 500:\n \x1b[2Jgone\u{7}\r"),
            "HTTP 500: [2Jgone"
        );
    }

    #[test]
    fn the_hub_key_goes_only_to_the_hub() {
        let sent = |url: &str, hub: &str, headers: &[(&str, &str)]| {
            let headers = headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            let url = url.to_string();
            let mut config = McpConfig {
                servers: BTreeMap::from([(
                    "s".to_string(),
                    McpServer {
                        url,
                        headers,
                        key: None,
                    },
                )]),
            };
            let (_sender, key) = watch::channel("hub-key".to_string());
            add_hub_key(&mut config, hub, &key);
            config.servers["s"].key.is_some()
        };
        let hub = "https://hub.oxen.ai/api/ai";
        for (url, hub) in [
            ("https://hub.oxen.ai/mcp?project=me/clips", hub),
            ("https://HUB.oxen.ai:443/mcp", hub),
            ("http://localhost:3001/mcp", "http://localhost:3001/api/ai"),
        ] {
            assert!(sent(url, hub, &[]), "{url}");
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
            assert!(!sent(url, hub, &[]), "{url}");
        }
        let own = [("authorization", "Bearer mine")];
        assert!(
            !sent("https://hub.oxen.ai/mcp", hub, &own),
            "the entry's own header wins"
        );
    }
}
