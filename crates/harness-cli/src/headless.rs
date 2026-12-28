//! Explicit endpoint limits and opt-in Harbor traces for fresh headless runs.
//! The persisted transcript retains steps evicted by context compaction.
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use harness_agent::{Agent, AgentConfig, RoleEfforts};
use harness_llm::ChatMessage;
use harness_store::HistoryStore;
use serde_json::{json, Value};

#[derive(Debug, clap::Args)]
pub(super) struct Headless {
    /// Total model context in tokens, overriding the cached catalog for this run.
    #[arg(long, requires = "print", conflicts_with_all = ["resume", "continue_last", "local", "draft_model"])]
    context_window: Option<NonZeroUsize>,

    /// Longest model reply in tokens. Also reserves space when compacting.
    #[arg(long, requires = "print", conflicts_with_all = ["resume", "continue_last", "local", "draft_model"])]
    max_output_tokens: Option<NonZeroUsize>,

    /// Remind the agent to finish within this many seconds. Does not kill the process.
    #[arg(long, requires = "coding", value_name = "SECONDS")]
    time_budget_secs: Option<NonZeroU32>,

    /// Reasoning effort for this run, including summaries. "default" omits the field.
    #[arg(long, requires = "print", value_parser = ["default", "none", "minimal", "low", "medium", "high", "xhigh", "max"])]
    reasoning_effort: Option<String>,

    /// Finish the lineup even if it spends past its dollar cap. Without this, a
    /// run the cap stops before its work is done exits with code 1.
    #[arg(long, requires = "print")]
    pub(super) ignore_cap: bool,

    /// Save headless transcript text and tool results as ATIF in a new private file.
    #[arg(long, requires = "print", conflicts_with_all = ["resume", "continue_last", "draft_model"], value_name = "FILE")]
    trajectory: Option<PathBuf>,
}

impl Headless {
    pub(super) fn apply(&self, config: &mut AgentConfig) -> Result<()> {
        if let Some(window) = self.context_window {
            config.context_window = Some(window.get());
        }
        if let Some(limit) = self.max_output_tokens {
            ensure!(
                config.context_window.is_none_or(|w| limit.get() < w),
                "--max-output-tokens must leave space for input in --context-window"
            );
            config.max_output_tokens = Some(limit.get());
            config.response_reserve = Some(limit.get());
        }
        if let Some(seconds) = self.time_budget_secs {
            config.time_budget = Some(std::time::Duration::from_secs(u64::from(seconds.get())));
        }
        if let Some(value) = &self.reasoning_effort {
            let effort = (value != "default").then(|| value.clone());
            config.reasoning_effort = effort.clone();
            config.efforts = RoleEfforts {
                side: effort.clone(),
                summary: effort.clone(),
                subagent: effort,
            };
        }
        Ok(())
    }

    pub(super) fn reserve_trajectory(&self) -> Result<Option<Trajectory<'_>>> {
        self.trajectory
            .as_deref()
            .map(Trajectory::create)
            .transpose()
    }
}

pub(super) struct Trajectory<'a> {
    path: &'a Path,
    file: File,
    last_seq: i64,
    published: usize,
}

impl<'a> Trajectory<'a> {
    // Reserve before paying for a turn. Keep this handle even if the agent
    // subsequently replaces the path with another file or a symlink.
    fn create(path: &'a Path) -> Result<Self> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .open(path)
            .with_context(|| format!("Creating trajectory {}", path.display()))?;
        Ok(Self {
            path,
            file,
            last_seq: -1,
            published: 0,
        })
    }

    pub(super) async fn capture(
        &mut self,
        run: impl std::future::Future<Output = i32>,
        store: &HistoryStore,
        session: &str,
        model: &str,
    ) -> i32 {
        tokio::pin!(run);
        loop {
            tokio::select! {
                code = &mut run => return code,
                _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {
                    if let Err(error) = self.checkpoint(store, session, model) {
                        // Preserve the paid turn. The final export can still rebuild from SQLite.
                        eprintln!("Cannot checkpoint {}: {error:#}", self.path.display());
                        return run.await;
                    }
                }
            }
        }
    }

    fn checkpoint(&mut self, store: &HistoryStore, session: &str, model: &str) -> Result<()> {
        let mut rows = store.stored_messages_after(session, self.last_seq)?;
        let mut history = rows
            .iter_mut()
            .map(|row| serde_json::from_value::<ChatMessage>(row.message.take()))
            .collect::<serde_json::Result<Vec<_>>>()?;
        // Calls and their observations are persisted separately. Leave a
        // pending batch behind the cursor until its final result lands.
        if let Some(index) = history.iter().rposition(|m| m.role != "tool") {
            if let Some(calls) = &history[index].tool_calls {
                if calls.len() > history.len() - index - 1 {
                    history.truncate(index);
                }
            }
        }
        let Some(last) = history.len().checked_sub(1).and_then(|i| rows.get(i)) else {
            return Ok(());
        };
        let new_steps = steps(&history, self.published)?;
        let added = new_steps.len();
        let mut bytes = Vec::new();
        if self.published == 0 {
            let mut header = atif(session, model);
            header["steps"] = Value::Array(new_steps);
            serde_json::to_writer(&mut bytes, &header)?;
            ensure!(
                bytes.ends_with(b"]}"),
                "Expected steps last in ATIF checkpoint"
            );
        } else {
            for step in new_steps {
                bytes.push(b',');
                serde_json::to_writer(&mut bytes, &step)?;
            }
            bytes.extend_from_slice(b"]}");
            // Only replace the closing ]}. Never reopen a path the agent controls.
            self.file.seek(SeekFrom::End(-2))?;
        }
        self.file.write_all(&bytes)?;
        self.last_seq = last.seq;
        self.published += added;
        Ok(())
    }

    pub(super) fn export(mut self, agent: &Agent) -> Result<()> {
        let history = agent
            .usage_store()
            .messages_typed_after::<ChatMessage>(agent.session_id(), -1)
            .context("Loading session for ATIF export")?;
        let steps = steps(&history, 0)?;
        let mut data = atif(agent.session_id(), agent.model());
        data["final_metrics"] = json!({
            "total_steps": steps.len(),
            "total_prompt_tokens": agent.prompt_tokens_used(),
            "total_completion_tokens": agent.completion_tokens_used(),
            "total_cached_tokens": agent.cached_prompt_tokens_used(),
        });
        data["steps"] = Value::Array(steps);
        self.file
            .rewind()
            .with_context(|| format!("Rewinding trajectory {}", self.path.display()))?;
        let mut writer = BufWriter::new(self.file);
        serde_json::to_writer(&mut writer, &data)
            .with_context(|| format!("Writing trajectory {}", self.path.display()))?;
        writer
            .flush()
            .with_context(|| format!("Flushing trajectory {}", self.path.display()))?;
        let end = writer
            .stream_position()
            .with_context(|| format!("Sizing trajectory {}", self.path.display()))?;
        writer
            .get_ref()
            .set_len(end)
            .with_context(|| format!("Finishing trajectory {}", self.path.display()))
    }
}

fn atif(session: &str, model: &str) -> Value {
    json!({
        "schema_version":"ATIF-v1.6",
        "session_id":session,
        "agent":{"name":"oxen-harness","version":env!("CARGO_PKG_VERSION"),"model_name":model},
    })
}

fn steps(history: &[ChatMessage], published: usize) -> Result<Vec<Value>> {
    let mut steps = Vec::new();
    let mut messages = history.iter().peekable();
    while let Some(message) = messages.next() {
        let source = match message.role.as_str() {
            "assistant" => "agent",
            "user" | "system" => &message.role,
            role => anyhow::bail!(
                "Unexpected {role} message in trajectory at step {}",
                published + steps.len() + 1
            ),
        };
        let mut step = json!({
            "step_id": published + steps.len() + 1,
            "source": source,
            "message": message.content_text().unwrap_or_default(),
        });
        if let Some(calls) = &message.tool_calls {
            let mut tools = Vec::new();
            for call in calls {
                // Malformed arguments are evidence of a model failure. Preserve them verbatim.
                let raw = &call.function.arguments;
                let args = match serde_json::from_str::<Value>(raw) {
                    Ok(v @ Value::Object(_)) => v,
                    _ => json!({"_raw":raw}),
                };
                tools.push(json!({
                    "tool_call_id": call.id,
                    "function_name": call.function.name,
                    "arguments": args,
                }));
            }
            step["tool_calls"] = Value::Array(tools);
            let mut results = Vec::new();
            while let Some(result) = messages.next_if(|m| m.role == "tool") {
                results.push(json!({
                    "source_call_id": result.tool_call_id,
                    "content": result.content_text().unwrap_or_default(),
                }));
            }
            if !results.is_empty() {
                step["observation"]["results"] = Value::Array(results);
            }
        }
        steps.push(step);
    }
    Ok(steps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserve_private_trajectory_before_inference_and_never_clobber_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trial.json");
        let first = Trajectory::create(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                first.file.metadata().unwrap().permissions().mode() & 0o077,
                0
            );
        }
        drop(first);
        std::fs::write(&path, "original").unwrap();
        let error = Trajectory::create(&path).err().unwrap();
        assert!(error.to_string().contains("trial.json"));
        assert_eq!(std::fs::read_to_string(path).unwrap(), "original");
    }

    #[test]
    fn checkpoints_only_publish_complete_steps_and_never_estimate_final_usage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trial.json");
        let mut target = Trajectory::create(&path).unwrap();
        let store = harness_store::HistoryStore::open_in_memory().unwrap();
        let session = store
            .create_session(&harness_store::SessionMeta::default())
            .unwrap();
        let snapshot = || serde_json::from_slice::<Value>(&std::fs::read(&path).unwrap()).unwrap();
        store
            .append_message(&session, &ChatMessage::user("Read"))
            .unwrap();
        store
            .append_message(
                &session,
                &json!({"role":"assistant","tool_calls":[
                    {"id":"a","function":{"name":"read","arguments":"{}"}},
                    {"id":"b","function":{"name":"read","arguments":"{}"}}
                ]}),
            )
            .unwrap();
        store
            .append_message(&session, &ChatMessage::tool_result("a", "first"))
            .unwrap();
        target.checkpoint(&store, &session, "model").unwrap();
        assert_eq!(snapshot()["steps"].as_array().unwrap().len(), 1);
        assert!(snapshot().get("final_metrics").is_none());
        store
            .append_message(&session, &ChatMessage::tool_result("b", "second"))
            .unwrap();
        target.checkpoint(&store, &session, "model").unwrap();
        target.checkpoint(&store, &session, "model").unwrap();
        let partial = snapshot();
        assert_eq!(partial["steps"].as_array().unwrap().len(), 2);
        assert_eq!(partial["steps"][1]["step_id"], 2);
        assert_eq!(
            partial["steps"][1]["observation"]["results"][1]["content"],
            "second"
        );
        store
            .append_message(&session, &ChatMessage::assistant("Finished"))
            .unwrap();
        target.checkpoint(&store, &session, "model").unwrap();
        assert_eq!(snapshot()["steps"][2]["message"], "Finished");
    }

    #[test]
    fn observations_stay_with_their_calls_including_invalid_arguments() {
        let history: Vec<ChatMessage> = serde_json::from_value(json!([
            {"role":"user","content":"List files"},
            {"role":"assistant","tool_calls":[
                {"id":"a","function":{"name":"ls","arguments":"{}"}},
                {"id":"b","function":{"name":"ls","arguments":"{"}}
            ]},
            {"role":"tool","tool_call_id":"b","content":"bad arguments"},
            {"role":"tool","tool_call_id":"a","content":"foo.rs"},
            {"role":"assistant","content":"Found one file"}
        ]))
        .unwrap();
        let steps = steps(&history, 0).unwrap();
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[1]["source"], "agent");
        assert_eq!(steps[1]["tool_calls"][1]["arguments"]["_raw"], "{");
        assert_eq!(steps[1]["observation"]["results"][1]["source_call_id"], "a");
        assert_eq!(steps[2]["step_id"], 3);
    }
}
