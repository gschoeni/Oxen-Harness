//! Numeric request diagnostics and an opt-in, tool-free review.
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{ensure, Context, Result};
use harness_agent::{Agent, AgentConfig};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{endpoint, theme::Ui, Args};

#[derive(Debug, clap::Args)]
pub(crate) struct AnalyzeArgs {
    /// Rolling history window in days.
    #[arg(long,default_value_t=10,value_parser=clap::value_parser!(u32).range(1..=365))]
    days: u32,
    /// Restrict diagnostics to one session.
    #[arg(long)]
    session: Option<String>,
    /// Include a complete eval JSONL run.
    #[arg(long)]
    benchmark: Option<PathBuf>,
    /// Compare the same tasks, attempts, model, and effort.
    #[arg(long, requires = "benchmark")]
    baseline: Option<PathBuf>,
    /// Send only aggregate metrics to the selected model for suggestions. Hosted calls cost credits.
    #[arg(long)]
    review: bool,
}

#[derive(Deserialize)]
struct Request {
    session: String,
    epoch_ms: u64,
    event: String,
    prefix: Option<String>,
    prefix_operation: Option<String>,
    tools_changed: Option<bool>,
    idle_ms: Option<u64>,
    latency_ms: Option<u64>,
    retries: Option<u32>,
    usage: Option<Usage>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Usage {
    full_prompt_tokens: Option<u64>,
    prompt_tokens: u64,
    completion_tokens: u64,
    cached_prompt_tokens: u64,
    cache_write_tokens: u64,
}
#[derive(Default, Serialize)]
struct Bucket {
    calls: u64,
    input_tokens: u64,
    input_not_cached: u64,
    completion_tokens: u64,
    retries: u64,
    missing_usage: u64,
}
impl Bucket {
    fn add(&mut self, r: &Request) {
        self.calls += 1;
        self.retries += u64::from(r.retries.unwrap_or(0));
        let Some(u) = &r.usage else {
            self.missing_usage += 1;
            return;
        };
        let cache = u.cached_prompt_tokens.saturating_add(u.cache_write_tokens);
        let input = u.full_prompt_tokens.unwrap_or_else(|| {
            if cache > u.prompt_tokens {
                cache.saturating_add(u.prompt_tokens)
            } else {
                u.prompt_tokens
            }
        });
        self.input_tokens = self.input_tokens.saturating_add(input);
        self.input_not_cached = self
            .input_not_cached
            .saturating_add(input.saturating_sub(u.cached_prompt_tokens));
        self.completion_tokens = self.completion_tokens.saturating_add(u.completion_tokens);
    }
}

fn requests(log: impl BufRead, since: u64, session: Option<&str>) -> Result<Value> {
    let mut previous = HashMap::new();
    let mut malformed = 0usize;
    let mut latency = Vec::new();
    let mut groups = BTreeMap::<_, Bucket>::new();
    let mut operations = BTreeMap::<_, usize>::new();
    let mut total = Bucket::default();
    for line in log.split(b'\n') {
        let line = line?;
        if line.is_empty() {
            continue;
        }
        let Ok(r) = serde_json::from_slice::<Request>(&line) else {
            malformed += 1;
            continue;
        };
        if r.event != "model_request"
            || r.epoch_ms < since
            || session.is_some_and(|id| id != r.session)
        {
            continue;
        }
        let prior = previous.insert(r.session.clone(), r.epoch_ms);
        let gap = r.idle_ms.or_else(|| {
            prior.map(|prev| {
                r.epoch_ms
                    .saturating_sub(r.latency_ms.unwrap_or(0))
                    .saturating_sub(prev)
            })
        });
        let group = if gap.is_some_and(|ms| ms >= 300_000) {
            "idle"
        } else if r.tools_changed == Some(true) {
            "tools_changed"
        } else {
            match r.prefix.as_deref() {
                Some("diverged") => "changed",
                Some("append_only") => "append_only",
                _ => "first_or_unknown",
            }
        };
        if let Some(ms) = r.latency_ms {
            latency.push(ms);
        }
        if let Some(op) = r.prefix_operation.as_deref() {
            let key = match op {
                "summary" => "summary",
                "prune" => "prune",
                "tools" => "tools",
                "compression" => "compression",
                "reminder" => "reminder",
                "messages" => "messages",
                _ => "other",
            };
            *operations.entry(key).or_default() += 1;
        }
        total.add(&r);
        groups.entry(group).or_default().add(&r);
    }
    latency.sort_unstable();
    Ok(
        json!({"sessions":previous.len(),"total":total,"groups":groups,"prefix_operations":operations,
        "p50_latency_ms":latency.get(latency.len()/2),"p95_latency_ms":latency.get(latency.len()*95/100),
        "malformed_lines":malformed}),
    )
}

const INSTRUCTIONS: &str = "In at most 350 words, rank three engineering experiments for this coding harness. \
    For each, cite two relevant numbers, state a hypothesis, a regression test, a benchmark target and a risk. \
    Start with the recommendations. Skip recaps. Address regressions and coverage gaps. \
    These are independent populations. Never infer ordering or causality from totals, or savings from bytes. \
    Missing prices are unknown. Input not cached includes writes. Groups are exclusive, idle (5+ min) first. \
    Overlap counts requested lines in explicit windows between potential mutations, not proven duplicate results. \
    Nonzero shell exits include expected probes. Existing safeguards include mandatory read-before-edit, \
    same-wave read batching, repeated line elision, and context compaction. Do not assume historical \
    sessions used the current build. No execution or edits.";

pub(super) async fn run(options: AnalyzeArgs, args: &Args, ui: &Ui) -> Result<()> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let since = now.saturating_sub(u64::from(options.days) * 86_400);
    let session = options.session.as_deref();
    let log = harness_config::paths::requests_log()?;
    let db = harness_config::paths::history_db()?;
    let request_stats = if log.try_exists()? {
        let file =
            std::fs::File::open(&log).with_context(|| format!("opening {}", log.display()))?;
        requests(BufReader::new(file), since * 1000, session)
            .with_context(|| format!("reading {}", log.display()))?
    } else {
        Value::Null
    };
    let activity = if db.try_exists()? {
        Some(
            harness_store::diagnostics::scan(&db, since as i64, session)
                .with_context(|| format!("scanning {}", db.display()))?,
        )
    } else {
        None
    };
    let benchmarks = options
        .benchmark
        .as_deref()
        .map(|path| super::bench::compare(path, options.baseline.as_deref()))
        .transpose()?;
    ensure!(
        benchmarks.is_some()
            || request_stats["sessions"].as_u64().is_some_and(|n| n > 0)
            || activity.as_ref().is_some_and(|a| a.tool_rounds > 0),
        "no harness activity found in this window"
    );
    let mut report = json!({"days":options.days,"requests":request_stats,"activity":activity,"benchmark":benchmarks});
    if options.review {
        let endpoint = endpoint::resolve_endpoint(args, None, false, ui).await;
        let config = AgentConfig {
            model: endpoint.model,
            response_reserve: Some(1800),
            ..Default::default()
        };
        let reviewer = Agent::detached(
            endpoint.client,
            config,
            Arc::new(endpoint::open_store()?),
            "",
        )?;
        let (advice, tokens) = reviewer
            .complete_as(
                INSTRUCTIONS,
                &serde_json::to_string(&report)?,
                "trace_review",
            )
            .await
            .context("reviewing aggregate trace metrics")?;
        ensure!(
            !advice.trim().is_empty(),
            "trace reviewer returned an empty answer"
        );
        report["review"] = json!({"suggestions":advice,"tokens":tokens});
    }
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counts_idle_and_changed_once_each_and_never_exports_log_free_text() {
        let log = |time, prefix: &str| {
            json!({"event":"model_request","session":"secret","epoch_ms":time,
            "model":"secret","prefix":prefix,"prefix_operation":"secret","latency_ms":10,
            "usage":{"prompt_tokens":3,"cached_prompt_tokens":900,"cache_write_tokens":80}})
            .to_string()
        };
        let lines = [
            log(1000, "first"),
            log(1200, "diverged"),
            log(400000, "diverged"),
            "broken".into(),
        ]
        .join("\n");
        let report = requests(lines.as_bytes(), 0, None).unwrap();
        assert_eq!(report["groups"]["idle"]["calls"], 1);
        assert_eq!(report["groups"]["changed"]["input_not_cached"], 83);
        assert_eq!(report["malformed_lines"], 1);
        assert!(!report.to_string().contains("secret"));
        let subset = requests(lines.as_bytes(), 1100, Some("other")).unwrap();
        assert_eq!(subset["sessions"], 0);
    }
}
