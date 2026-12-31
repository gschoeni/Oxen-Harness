//! One service per externally owned session. This isolates project defaults,
//! permission round trips, subprocess lifetimes and client-supplied MCP tools.
use super::{Mode, Run, Sink};
use harness_host::{ExternalClient, SessionService};
use harness_protocol::SessionInfo;
use harness_store::HistoryStore;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

pub struct Chat {
    pub service: Arc<SessionService>,
    pub run: Option<Run>,
}

pub fn root(path: &str) -> Result<PathBuf, String> {
    let path = Path::new(path);
    if !path.is_absolute() || !path.is_dir() {
        return Err("cwd must be an existing absolute directory".into());
    }
    path.canonicalize()
        .map_err(|e| format!("opening {}: {e}", path.display()))
}

pub fn list(store: &HistoryStore, params: &Value) -> Result<Value, String> {
    let cwd = params
        .get("cwd")
        .filter(|v| !v.is_null())
        .map(|v| root(v.as_str().ok_or("invalid cwd")?))
        .transpose()?;
    let offset = match params.get("cursor").filter(|v| !v.is_null()) {
        None => 0,
        Some(v) => v
            .as_str()
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or("invalid cursor")?,
    };
    let mut sessions: Vec<_> = store
        .list_sessions()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|r| {
            r.source.is_empty() && cwd.as_ref().is_none_or(|p| p == Path::new(&r.workspace))
        })
        .skip(offset)
        .take(101)
        .map(|r| json!({"sessionId":r.id,"cwd":r.workspace,"title":r.title}))
        .collect();
    let mut result = json!({});
    if sessions.len() > 100 {
        sessions.pop();
        result["nextCursor"] = json!((offset + 100).to_string());
    }
    result["sessions"] = Value::Array(sessions);
    Ok(result)
}

pub fn options(info: &SessionInfo) -> Value {
    let mut models: Vec<_> = harness_runtime::models::catalog()
        .into_iter()
        .map(|m| json!({"value":m.id,"name":if m.name.is_empty(){m.id}else{m.name}}))
        .collect();
    if !models.iter().any(|m| m["value"] == info.model) {
        models.insert(0, json!({"value":info.model,"name":info.model}));
    }
    json!([{"id":"model","category":"model","type":"select","name":"Model","currentValue":info.model,"options":models}])
}

impl Chat {
    pub async fn open(
        mode: Mode,
        store: Arc<HistoryStore>,
        sink: Sink,
        params: Value,
        resume: Option<String>,
        model: Option<String>,
    ) -> Result<(Self, SessionInfo), String> {
        let dir = root(params["cwd"].as_str().ok_or("missing cwd")?)?;
        if let Some(id) = &resume {
            let recorded = store.resumable_workspace(id).map_err(|e| e.to_string())?;
            if recorded
                .canonicalize()
                .map_err(|e| format!("opening session workspace: {e}"))?
                != dir
            {
                return Err("session belongs to a different workspace".into());
            }
        }
        if params.get("systemPrompt").is_some_and(|p| !p.is_null()) {
            return Err("custom system prompts are unsupported".into());
        }
        let servers = super::mcp::connect(&dir, params.get("mcpServers")).await?;
        let mut builder = SessionService::builder(Arc::new(sink))
            .store(store)
            .active_project(dir)
            .external_client(ExternalClient {
                questions: mode == Mode::Native,
                servers,
            });
        let override_model = model.is_some();
        if let Some(model) = model {
            builder = builder.cloud_model(model)
        }
        let service = Arc::new(builder.build());
        if override_model {
            *service.local_model.lock().await = None
        }
        let info = match resume {
            None => service.new_session().await?,
            Some(id) => service.resume_session(&id).await?.info,
        };
        service
            .set_session_permission_mode(
                &info.session_id,
                harness_permissions::PermissionMode::Cautious,
            )
            .await?;
        let info = service.session_info().await?;
        Ok((Self { service, run: None }, info))
    }

    pub async fn cancel(&self, sid: &str) {
        if let Some(run) = &self.run {
            run.token.cancel();
            self.service.cancel_turn(sid).await;
        }
    }

    pub async fn cleanup(&self, sid: &str) {
        for task in self.service.list_tasks(sid).await {
            if task.running {
                if let Err(e) = self.service.kill_task(sid, task.id).await {
                    eprintln!("stopping session task {}: {e}", task.id)
                }
            }
        }
        self.service.dev_servers.stop_all().await;
        self.service.release_local_model().await;
    }
}
