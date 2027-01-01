//! One service per externally owned session. This isolates project defaults,
//! permission round trips, subprocess lifetimes and client-supplied MCP tools.
use super::{Mode, Run, Sink};
use harness_host::{ExternalClient, SessionService};
use harness_protocol::SessionInfo;
use harness_store::{HistoryStore, ModelUsage};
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

/// Unix seconds as an RFC 3339 UTC timestamp, the form ACP gives times in.
pub fn timestamp(seconds: i64) -> String {
    let (days, rest) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Days since 1970 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    )
}

/// A chat as a list shows it. `updatedAt` is the ACP field. The rest is
/// Oxen's own and goes where ACP keeps extensions.
fn listed(row: &harness_store::ThreadRow) -> Value {
    json!({"sessionId":row.id,"cwd":row.workspace,"title":row.title,
        "updatedAt":timestamp(row.last_activity_at),
        "_meta":{"oxen":{"createdAt":timestamp(row.created_at),"model":row.model,
            "messageCount":row.message_count}}})
}

/// Native root chats that have a message, most recently active first.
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
        .thread_rows()
        .map_err(|e| e.to_string())?
        .iter()
        .filter(|r| cwd.as_ref().is_none_or(|p| p == Path::new(&r.workspace)))
        .skip(offset)
        .take(101)
        .map(listed)
        .collect();
    let mut result = json!({});
    if sessions.len() > 100 {
        sessions.pop();
        result["nextCursor"] = json!((offset + 100).to_string());
    }
    result["sessions"] = Value::Array(sessions);
    Ok(result)
}

/// A chat's stored messages without opening it: nothing is loaded, no tool
/// server starts and its settings stay as they are. `after` is the last
/// `seq` the caller already has, so a client following a chat that another
/// process is running reads only what is new.
pub fn read(store: &HistoryStore, params: &Value) -> Result<Value, String> {
    let sid = params["sessionId"].as_str().ok_or("missing session ID")?;
    let after = match params.get("after").filter(|v| !v.is_null()) {
        None => -1,
        Some(v) => v.as_i64().ok_or("after must be a message seq")?,
    };
    let workspace = store.resumable_workspace(sid).map_err(|e| e.to_string())?;
    let entries: Vec<Value> = store
        .stored_messages_after(sid, after)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|m| {
            json!({"seq":m.seq,"createdAt":timestamp(m.created_at),
                "synthetic":m.synthetic,"message":m.message})
        })
        .collect();
    Ok(json!({"session":sid,"cwd":workspace,"entries":entries}))
}

/// What a chat has spent, its subagents included, by model.
pub fn usage(store: &HistoryStore, sid: &str) -> Result<Vec<ModelUsage>, String> {
    store
        .usage_for_tree_by_model(sid)
        .map_err(|e| e.to_string())
}

/// What was spent between two readings of [`usage`]: the cost of one prompt.
pub fn spent(before: &[ModelUsage], after: &[ModelUsage]) -> Vec<ModelUsage> {
    let same = |a: &ModelUsage, b: &ModelUsage| {
        a.model == b.model
            && a.source == b.source
            && a.cost_nanos.is_some() == b.cost_nanos.is_some()
    };
    after
        .iter()
        .filter_map(|now| {
            let mut row = now.clone();
            if let Some(then) = before.iter().find(|then| same(then, now)) {
                row.prompt_tokens -= then.prompt_tokens;
                row.completion_tokens -= then.completion_tokens;
                row.cached_prompt_tokens -= then.cached_prompt_tokens;
                row.cache_write_tokens -= then.cache_write_tokens;
                row.calls -= then.calls;
                row.cost_nanos = row.cost_nanos.zip(then.cost_nanos).map(|(a, b)| a - b);
            }
            (row.calls > 0).then_some(row)
        })
        .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_rfc_3339_in_utc() {
        assert_eq!(timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(timestamp(951_782_399), "2000-02-28T23:59:59Z");
        assert_eq!(timestamp(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(timestamp(1_798_394_880), "2026-12-27T18:08:00Z");
    }

    fn row(model: &str, calls: i64, tokens: i64, cost: Option<i64>) -> ModelUsage {
        ModelUsage {
            model: model.into(),
            source: "oxen_cloud".into(),
            prompt_tokens: tokens,
            completion_tokens: tokens / 10,
            cached_prompt_tokens: 0,
            cache_write_tokens: 0,
            calls,
            cost_nanos: cost,
        }
    }

    #[test]
    fn a_prompt_s_spend_is_what_the_chat_s_totals_grew_by() {
        let before = [row("a", 2, 1_000, Some(500))];
        let after = [row("a", 3, 1_600, Some(800)), row("b", 1, 40, None)];
        let spent = spent(&before, &after);
        assert_eq!(spent.len(), 2);
        assert_eq!((spent[0].calls, spent[0].prompt_tokens), (1, 600));
        assert_eq!(spent[0].cost_nanos, Some(300));
        assert_eq!((spent[1].model.as_str(), spent[1].calls), ("b", 1));
        // A model the prompt never called is left out.
        assert!(super::spent(&after, &after).is_empty());
    }
}
