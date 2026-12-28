//! The cloud model catalog, shared by the CLI and desktop app.
//!
//! The catalog is what the configured endpoint hosts: every chat model it
//! flags as able to use tools, refreshed by each catalog fetch (see
//! [`harness_local::agent_models`]). Nobody has to add a model to use it, and
//! one the endpoint retires drops out.
//!
//! `~/.oxen-harness/models.json` (versioned, safe to share — no secrets)
//! holds only the user's own choices: the default model, and models added by
//! id because the endpoint doesn't list them as agents. A fresh install
//! starts on [`harness_core::DEFAULT_MODEL`].

use harness_config::paths;
use harness_local::agent_models::AgentModel;
use serde::{Deserialize, Serialize};

use crate::{connection, RuntimeError};

/// Schema version for `models.json`.
pub const SCHEMA_VERSION: u32 = 1;

/// A model the user can pick. `id` is the string sent to the inference API;
/// `name` is a friendly label for the UI.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelEntry {
    pub id: String,
    pub name: String,
}

/// A catalog entry as rendered in the UI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CloudModel {
    pub id: String,
    pub name: String,
    /// Whether new chats start on it.
    pub selected: bool,
    /// Whether the endpoint lists it as an agent model. These come and go
    /// with the endpoint's catalog; the user can't remove one.
    pub hosted: bool,
    /// Whether it is saved in the user's own list.
    pub custom: bool,
    /// Release date (`YYYY-MM-DD`), when the endpoint reports one.
    pub released_at: Option<String>,
}

/// Persisted state: the selected default model id (blank = see [`selected`])
/// and the user's additions to what the endpoint hosts.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ModelsConfig {
    /// The selected cloud model id (the default for new cloud chats).
    #[serde(default)]
    pub selected: String,
    #[serde(default)]
    pub custom: Vec<ModelEntry>,
    /// The local model the user last picked (cleared when a cloud model is
    /// chosen). A remembered choice only: no host starts it at launch, since
    /// that would commit a model's worth of memory before the user asked.
    /// The desktop picker and `oxen-harness --local <id>` are how it runs.
    #[serde(default)]
    pub active_local: String,
    /// The combo the user last put a chat on (blank when they last picked a
    /// single model). New chats start on it, as they start on the last model.
    /// Read under its name from before the rename too, so the choice survives.
    #[serde(default, alias = "lineup", skip_serializing_if = "String::is_empty")]
    pub combo: String,
}

/// Read the persisted config (empty if the file is absent or unreadable).
pub fn load() -> ModelsConfig {
    crate::config::load_or_default(paths::models_file())
}

/// Atomically persist the config and snapshot the config repo.
fn write(cfg: &ModelsConfig) -> Result<(), RuntimeError> {
    crate::config::write_and_snapshot(&paths::models_file()?, SCHEMA_VERSION, cfg, "Update models")
}

/// The selected default model id: the persisted choice, else the first model
/// the user added, else the system fallback ([`harness_core::DEFAULT_MODEL`])
/// so a fresh install can still chat before picking one.
pub fn selected() -> String {
    let cfg = load();
    let s = cfg.selected.trim();
    if !s.is_empty() {
        return s.to_string();
    }
    cfg.custom
        .into_iter()
        .next()
        .map(|m| m.id)
        .unwrap_or_else(|| harness_core::DEFAULT_MODEL.to_string())
}

/// The full catalog: the agent models the configured endpoint hosts, newest
/// release first, then the user's own additions, then the default when neither
/// lists it (so the model in use is never missing). Reads the last fetch, so
/// it works offline; [`refresh`] brings it up to date.
pub fn catalog() -> Vec<CloudModel> {
    let base_url = connection::effective_base_url(&connection::load());
    merge(
        harness_local::agent_models::load(&base_url),
        load().custom,
        &selected(),
    )
}

fn merge(hosted: Vec<AgentModel>, mut custom: Vec<ModelEntry>, selected: &str) -> Vec<CloudModel> {
    let mut models: Vec<CloudModel> = hosted
        .into_iter()
        .map(|m| {
            let saved = custom.iter().position(|c| c.id == m.id);
            let renamed = saved
                .map(|i| custom.remove(i).name)
                .filter(|name| *name != m.id);
            CloudModel {
                selected: m.id == selected,
                name: renamed.unwrap_or(m.name),
                id: m.id,
                hosted: true,
                custom: saved.is_some(),
                released_at: m.released_at,
            }
        })
        .collect();
    models.extend(custom.into_iter().map(|c| CloudModel {
        selected: c.id == selected,
        id: c.id,
        name: c.name,
        custom: true,
        ..Default::default()
    }));
    if !models.iter().any(|m| m.selected) {
        models.push(CloudModel {
            id: selected.to_string(),
            name: selected.to_string(),
            selected: true,
            ..Default::default()
        });
    }
    models
}

/// Fetch the configured endpoint's catalog and return the updated list. On an
/// error the last fetched list still stands.
pub async fn refresh() -> Result<Vec<CloudModel>, RuntimeError> {
    let base_url = connection::effective_base_url(&connection::load());
    let key = connection::effective_api_key(&base_url);
    let token = (!key.trim().is_empty()).then_some(key);
    harness_local::source::refresh_catalog(&base_url, token.as_deref()).await?;
    Ok(catalog())
}

/// Add a model the endpoint doesn't list as an agent (or rename one it does).
/// Returns the updated catalog. With no default chosen, the first model added
/// becomes it via [`selected`]'s fallback.
pub fn add(id: &str, name: &str) -> Result<Vec<CloudModel>, RuntimeError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(RuntimeError::Invalid("model id cannot be empty".into()));
    }
    let name = if name.trim().is_empty() {
        id
    } else {
        name.trim()
    };
    let mut cfg = load();
    if let Some(existing) = cfg.custom.iter_mut().find(|e| e.id == id) {
        existing.name = name.to_string();
    } else {
        cfg.custom.push(ModelEntry {
            id: id.to_string(),
            name: name.to_string(),
        });
    }
    write(&cfg)?;
    Ok(catalog())
}

/// Remove a model from the user's own list. If it was selected, the selection falls back to the first
/// remaining model (or the system default). Returns the updated catalog.
pub fn remove(id: &str) -> Result<Vec<CloudModel>, RuntimeError> {
    let mut cfg = load();
    cfg.custom.retain(|e| e.id != id);
    if cfg.selected == id {
        cfg.selected.clear();
    }
    write(&cfg)?;
    Ok(catalog())
}

/// Persist the selected cloud model id (blank clears it to the default). Picking
/// a cloud model also deactivates any persisted local model.
pub fn set_selected(id: &str) -> Result<(), RuntimeError> {
    let mut cfg = load();
    cfg.selected = id.trim().to_string();
    cfg.active_local.clear();
    write(&cfg)
}

/// The local model the user last picked, if any. Informational — see
/// [`ModelsConfig::active_local`]; never a reason to start a server.
pub fn active_local() -> Option<String> {
    let v = load().active_local.trim().to_string();
    (!v.is_empty()).then_some(v)
}

/// Remember the local model the user picked (empty clears it). Remembered,
/// not restored: the next launch still boots on the selected cloud model.
pub fn set_active_local(id: &str) -> Result<(), RuntimeError> {
    let mut cfg = load();
    cfg.active_local = id.trim().to_string();
    write(&cfg)
}

/// The combo new chats start on, if the user's last pick was a combo.
pub fn selected_combo() -> Option<String> {
    Some(load().combo.trim().to_string()).filter(|name| !name.is_empty())
}

/// Remember `name` as the combo new chats start on, or forget it with
/// `None` (the user went back to a single model). Writes only on a change.
pub fn set_selected_combo(name: Option<&str>) -> Result<(), RuntimeError> {
    let mut cfg = load();
    let name = name.map(str::trim).unwrap_or_default();
    if cfg.combo == name {
        return Ok(());
    }
    cfg.combo = name.to_string();
    write(&cfg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::with_temp_home;

    fn hosted(id: &str, name: &str) -> AgentModel {
        AgentModel {
            id: id.into(),
            name: name.into(),
            released_at: Some("2026-12-21".into()),
        }
    }

    fn entry(id: &str, name: &str) -> ModelEntry {
        ModelEntry {
            id: id.into(),
            name: name.into(),
        }
    }

    fn ids(models: &[CloudModel]) -> Vec<&str> {
        models.iter().map(|m| m.id.as_str()).collect()
    }

    #[test]
    fn hosted_models_lead_and_the_users_own_follow() {
        let models = merge(
            vec![
                hosted("new", "New"),
                hosted("old", "Old"),
                hosted("bare", "Bare"),
            ],
            vec![
                entry("mine", "Mine"),
                entry("old", "Old Faithful"),
                entry("bare", "bare"),
            ],
            "new",
        );
        assert_eq!(ids(&models), ["new", "old", "bare", "mine"]);
        assert!(models[0].selected && models[0].hosted && !models[0].custom);
        assert_eq!(models[1].name, "Old Faithful", "a rename is kept");
        assert_eq!(models[2].name, "Bare", "saving a bare id is no rename");
        assert!(models[3].custom && !models[3].hosted);
    }

    #[test]
    fn the_default_stays_listed_once_the_endpoint_retires_it() {
        let models = merge(vec![hosted("new", "New")], Vec::new(), "retired");
        assert_eq!(ids(&models), ["new", "retired"]);
        assert!(models[1].selected && !models[1].hosted);
    }

    #[test]
    fn a_refresh_lists_the_endpoints_agent_models_and_a_failed_one_keeps_them() {
        with_temp_home(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let mut server = mockito::Server::new();
            connection::set_oxen_host(&format!("{}/api/ai", server.url())).unwrap();
            set_selected("agent").unwrap();
            let path = "/api/ai/models";
            let listing = server
                .mock("GET", path)
                .with_body(
                    r#"{"data":[
                        {"id":"agent","display_name":"Agent","endpoint":"/chat/completions",
                         "can_run_inference":true,"capabilities":{"tools":true}},
                        {"id":"chatty","endpoint":"/chat/completions",
                         "can_run_inference":true,"capabilities":{"tools":false}},
                        {"id":"painter","endpoint":"/images/generate",
                         "can_run_inference":true,"capabilities":{"tools":false}}
                    ]}"#,
                )
                .create();
            let fresh = runtime.block_on(refresh()).unwrap();
            assert_eq!(ids(&fresh), ["agent"]);
            assert!(
                load().custom.is_empty(),
                "nothing is written to the user's list"
            );

            listing.remove();
            server.mock("GET", path).with_status(404).create();
            let error = runtime.block_on(refresh()).unwrap_err().to_string();
            assert!(error.contains("404"), "{error}");
            assert_eq!(catalog(), fresh);
        });
    }

    #[test]
    fn empty_catalog_falls_back_to_the_system_default() {
        with_temp_home(|| {
            assert_eq!(selected(), harness_core::DEFAULT_MODEL);
            let models = catalog();
            assert_eq!(ids(&models), [harness_core::DEFAULT_MODEL]);
            assert!(models[0].selected && !models[0].hosted && !models[0].custom);
        });
    }

    #[test]
    fn first_added_model_becomes_the_default() {
        with_temp_home(|| {
            add("my-model", "My Model").unwrap();
            add("other-model", "Other").unwrap();
            // No explicit selection yet — the first addition is the default.
            assert_eq!(selected(), "my-model");
            assert!(catalog().iter().any(|m| m.id == "my-model" && m.selected));
        });
    }

    #[test]
    fn add_select_remove_model() {
        with_temp_home(|| {
            add("my-model", "My Model").unwrap();
            assert!(catalog().iter().any(|m| m.id == "my-model"));

            set_selected("my-model").unwrap();
            assert_eq!(selected(), "my-model");
            assert!(catalog().iter().any(|m| m.id == "my-model" && m.selected));

            remove("my-model").unwrap();
            assert!(!catalog().iter().any(|m| m.id == "my-model"));
            // Selection fell back to the system default once its model was removed.
            assert_eq!(selected(), harness_core::DEFAULT_MODEL);
        });
    }

    #[test]
    fn active_local_persists_and_cloud_selection_clears_it() {
        with_temp_home(|| {
            assert_eq!(active_local(), None);
            set_active_local("qwen3-8b-q4-k-m").unwrap();
            assert_eq!(active_local().as_deref(), Some("qwen3-8b-q4-k-m"));
            // Selecting a cloud model deactivates the local one.
            set_selected("claude-sonnet-4-6").unwrap();
            assert_eq!(active_local(), None);
            assert_eq!(selected(), "claude-sonnet-4-6");
        });
    }

    #[test]
    fn re_adding_a_model_renames_instead_of_duplicating() {
        with_temp_home(|| {
            add("my-model", "My Model").unwrap();
            add("my-model", "Renamed").unwrap();
            let cat = catalog();
            assert_eq!(ids(&cat), ["my-model"]);
            assert_eq!(cat[0].name, "Renamed");
        });
    }
}
