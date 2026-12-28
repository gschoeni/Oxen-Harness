//! The endpoint's agent models: the chat models its catalog says can drive
//! tools, newest release first.
//!
//! A harness turn is a tool loop, so a model that can't call tools is no use
//! as the session model. The Oxen catalog flags the ones that can
//! (`capabilities.tools`), and that list is the cloud catalog every picker
//! shows (see `harness_runtime::models::catalog`), so a model the hub started
//! hosting yesterday is there without the user adding it.
//!
//! Each catalog fetch (see `source::fetch_oxen_models`) *replaces* the cached
//! list — unlike the limits and rates caches, which merge — because the point
//! is what the endpoint offers now: a retired model must drop out. The list
//! is kept per endpoint: a session on another server (`--host`, or a local
//! llama-server) fetches that server's catalog, which must not stand in for
//! the hub's. Pickers that render synchronously (the CLI's `/model` completion) read the file;
//! pickers that can await refresh it with a fetch first.

use harness_config::{paths, read_versioned, write_versioned};
use serde::{Deserialize, Serialize};

/// Schema version for `agent-models.json`.
pub const SCHEMA_VERSION: u32 = 2;

/// How many endpoints' lists are kept, most recently changed first. A local
/// model server gets a new port, and so a new entry, on every start.
const MAX_ENDPOINTS: usize = 8;

/// A tool-capable chat model the endpoint hosts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentModel {
    /// The id sent to the inference API.
    pub id: String,
    /// Display name (the id when the catalog gives none).
    pub name: String,
    /// Release date (`YYYY-MM-DD`), when the catalog reports one.
    #[serde(default)]
    pub released_at: Option<String>,
}

/// What [`select`] needs from one catalog row.
pub(crate) struct CatalogRow<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub endpoint: &'a str,
    pub tools: Option<bool>,
    pub runnable: Option<bool>,
    pub released_at: Option<&'a str>,
}

/// The agent models in a catalog, newest release first (undated last, then
/// by name).
///
/// - Only chat models, when the catalog annotates routes at all; an endpoint
///   that doesn't (a self-hosted server) lists everything rather than nothing.
/// - Only rows that can run inference.
/// - Only rows flagged `tools: true` — unless no row is, in which case the
///   catalog doesn't carry the flag meaningfully and filtering on it would
///   empty the picker.
pub(crate) fn select<'a>(rows: impl IntoIterator<Item = CatalogRow<'a>>) -> Vec<AgentModel> {
    let rows: Vec<CatalogRow<'a>> = rows.into_iter().collect();
    let routed = rows.iter().any(|r| !r.endpoint.is_empty());
    let flagged = rows.iter().any(|r| r.tools == Some(true));
    let mut models: Vec<AgentModel> = rows
        .into_iter()
        .filter(|r| !routed || r.endpoint == "/chat/completions")
        .filter(|r| r.runnable != Some(false))
        .filter(|r| !flagged || r.tools == Some(true))
        .map(|r| AgentModel {
            id: r.id.to_string(),
            name: if r.name.is_empty() { r.id } else { r.name }.to_string(),
            released_at: r.released_at.filter(|d| !d.is_empty()).map(str::to_string),
        })
        .collect();
    models.sort_by(|a, b| {
        b.released_at
            .cmp(&a.released_at)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    models
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct AgentModelsFile {
    #[serde(default)]
    endpoints: Vec<EndpointModels>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct EndpointModels {
    base_url: String,
    models: Vec<AgentModel>,
}

fn endpoint_key(base_url: &str) -> &str {
    base_url.trim().trim_end_matches('/')
}

/// The agent models the last catalog fetch from `base_url` reported. Empty
/// until a fetch from it has ever landed.
pub fn load(base_url: &str) -> Vec<AgentModel> {
    let Ok(path) = paths::agent_models_file() else {
        return Vec::new();
    };
    read_versioned::<AgentModelsFile>(&path)
        .1
        .endpoints
        .into_iter()
        .find(|e| e.base_url == endpoint_key(base_url))
        .map(|e| e.models)
        .unwrap_or_default()
}

/// Replace `base_url`'s cached list with a fresh fetch's. Best-effort: a cache write
/// must never fail the fetch that fed it. An empty list is not written — a
/// catalog that briefly returns nothing shouldn't blank every picker.
pub(crate) fn record(base_url: &str, models: Vec<AgentModel>) {
    if models.is_empty() {
        return;
    }
    let Ok(path) = paths::agent_models_file() else {
        return;
    };
    let fresh = EndpointModels {
        base_url: endpoint_key(base_url).to_string(),
        models,
    };
    let mut file = read_versioned::<AgentModelsFile>(&path).1;
    if file.endpoints.contains(&fresh) {
        return;
    }
    file.endpoints.retain(|e| e.base_url != fresh.base_url);
    file.endpoints.insert(0, fresh);
    file.endpoints.truncate(MAX_ENDPOINTS);
    let _ = write_versioned(&path, SCHEMA_VERSION, &file);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row<'a>(
        id: &'a str,
        endpoint: &'a str,
        tools: Option<bool>,
        released_at: Option<&'a str>,
    ) -> CatalogRow<'a> {
        CatalogRow {
            id,
            name: "",
            endpoint,
            tools,
            runnable: Some(true),
            released_at,
        }
    }

    fn ids(models: &[AgentModel]) -> Vec<&str> {
        models.iter().map(|m| m.id.as_str()).collect()
    }

    const HUB: &str = "https://hub.test/api/ai";

    fn model(id: &str) -> AgentModel {
        AgentModel {
            id: id.into(),
            name: id.into(),
            released_at: None,
        }
    }

    #[test]
    fn keeps_tool_capable_chat_models_newest_first() {
        let chat = "/chat/completions";
        let models = select([
            row("old-agent", chat, Some(true), Some("2026-01-01")),
            row("no-tools", chat, Some(false), Some("2026-12-01")),
            row(
                "painter",
                "/images/generate",
                Some(true),
                Some("2026-11-01"),
            ),
            row("new-agent", chat, Some(true), Some("2026-11-09")),
            row("undated-agent", chat, Some(true), None),
        ]);
        assert_eq!(ids(&models), ["new-agent", "old-agent", "undated-agent"]);
        assert_eq!(
            models[0].name, "new-agent",
            "a missing name falls back to the id"
        );
    }

    #[test]
    fn a_model_that_cannot_run_inference_is_left_out() {
        let mut parked = row("parked", "/chat/completions", Some(true), None);
        parked.runnable = Some(false);
        let models = select([parked, row("live", "/chat/completions", Some(true), None)]);
        assert_eq!(ids(&models), ["live"]);
    }

    #[test]
    fn a_catalog_without_the_tools_flag_lists_every_chat_model() {
        let models = select([row("a", "", None, None), row("b", "", Some(false), None)]);
        assert_eq!(ids(&models), ["a", "b"]);
    }

    #[test]
    fn each_fetch_replaces_the_list_but_an_empty_one_is_ignored() {
        let _home = crate::temp_harness_dir();
        assert!(load(HUB).is_empty());
        record(HUB, vec![model("retiring"), model("staying")]);
        record(HUB, vec![model("staying"), model("brand-new")]);
        assert_eq!(ids(&load(HUB)), ["staying", "brand-new"]);
        record(HUB, Vec::new());
        assert_eq!(ids(&load(HUB)), ["staying", "brand-new"]);
    }

    #[test]
    fn another_servers_catalog_leaves_the_hubs_list_alone() {
        let _home = crate::temp_harness_dir();
        record(HUB, vec![model("hosted")]);
        record("http://127.0.0.1:9001/v1", vec![model("on-this-machine")]);
        assert_eq!(ids(&load(HUB)), ["hosted"]);
        assert_eq!(ids(&load(&format!("{HUB}/"))), ["hosted"]);
        assert_eq!(ids(&load("http://127.0.0.1:9001/v1")), ["on-this-machine"]);

        for port in 0..MAX_ENDPOINTS {
            record(&format!("http://127.0.0.1:{port}/v1"), vec![model("m")]);
        }
        assert!(load(HUB).is_empty(), "the oldest lists are dropped");
    }
}
