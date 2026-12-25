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
    #[serde(flatten)]
    settings: Settings,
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
#[derive(Deserialize, PartialEq)]
struct Settings {
    model: Option<String>,
    service_tier: Option<String>,
    reasoning_effort: Option<String>,
}

impl Usage {
    fn full(&self) -> u64 {
        let detailed = self
            .cached_prompt_tokens
            .saturating_add(self.cache_write_tokens);
        self.full_prompt_tokens.unwrap_or_else(|| {
            if detailed > self.prompt_tokens {
                detailed.saturating_add(self.prompt_tokens)
            } else {
                self.prompt_tokens
            }
        })
    }
}

struct Previous {
    end: u64,
    settings: Settings,
    hit: bool,
    miss_after_hit: bool,
}

/// A subset of append-only traffic. One miss surrounded by strong hits is
/// particularly useful for separating transient behavior from a cold prefix.
#[derive(Default, Serialize)]
struct WarmMisses {
    calls: usize,
    input_not_cached: u64,
    under_one_second: usize,
    between_hits: usize,
}

impl WarmMisses {
    fn observe(
        &mut self,
        r: Request,
        prior: Option<&Previous>,
        gap: Option<u64>,
        group: &str,
    ) -> Previous {
        let comparable = group == "append_only"
            && gap.is_some()
            && r.settings.model.is_some()
            && prior.is_some_and(|prev| prev.settings == r.settings)
            && r.retries.unwrap_or(0) == 0;
        let mut hit = false;
        let mut miss_after_hit = false;
        if let Some(u) = r.usage {
            let full = u.full();
            hit = full > 0 && u.cached_prompt_tokens >= full - full / 5;
            if comparable && hit && prior.is_some_and(|prev| prev.miss_after_hit) {
                self.between_hits += 1;
            }
            if comparable && full > 20_000 && u.cached_prompt_tokens < full.div_ceil(5) {
                self.calls += 1;
                self.input_not_cached = self
                    .input_not_cached
                    .saturating_add(full - u.cached_prompt_tokens);
                self.under_one_second += usize::from(gap.is_some_and(|ms| ms < 1000));
                miss_after_hit = prior.is_some_and(|prev| prev.hit);
            }
        }
        Previous {
            end: r.epoch_ms,
            settings: r.settings,
            hit,
            miss_after_hit,
        }
    }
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
        let input = u.full();
        self.input_tokens = self.input_tokens.saturating_add(input);
        self.input_not_cached = self
            .input_not_cached
            .saturating_add(input.saturating_sub(u.cached_prompt_tokens));
        self.completion_tokens = self.completion_tokens.saturating_add(u.completion_tokens);
    }
}

fn requests(log: impl BufRead, since: u64, session: Option<&str>) -> Result<Value> {
    let mut previous = HashMap::<String, Previous>::new();
    let mut misses = WarmMisses::default();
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
        let prior = previous.get(&r.session);
        let gap = r.idle_ms.or_else(|| {
            r.epoch_ms
                .checked_sub(r.latency_ms.unwrap_or(0))?
                .checked_sub(prior?.end)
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
                "memory" => "memory",
                "messages" => "messages",
                _ => "other",
            };
            *operations.entry(key).or_default() += 1;
        }
        total.add(&r);
        groups.entry(group).or_default().add(&r);
        previous.insert(r.session.clone(), misses.observe(r, prior, gap, group));
    }
    latency.sort_unstable();
    Ok(
        json!({"sessions":previous.len(),"total":total,"groups":groups,"warm_misses":misses,"prefix_operations":operations,
        "p50_latency_ms":latency.get(latency.len()/2),"p95_latency_ms":latency.get(latency.len()*95/100),
        "malformed_lines":malformed}),
    )
}

const INSTRUCTIONS: &str = "In at most 350 words, rank up to three experiments to improve this harness across projects. \
    For each, cite two relevant numbers and their source, hypothesize a root cause and give a way to disprove it. \
    Separate harness behavior from model variance, infrastructure and grading issues. \
    If there is insufficient evidence, recommend only the smallest diagnostic that could resolve the uncertainty. \
    Reject task-specific shortcuts, verifier hints and weaker checks. Use signals available in ordinary sessions. \
    Give a regression test in a different workflow and a negative control that should stay unchanged. \
    Propose a matched comparison on held-out tasks or fresh user sessions. State a measurable target \
    and risks to quality, cost and latency. Flag regressions and coverage gaps. A tuning case cannot establish generalization. \
    Keep real usage and benchmark evidence separate. Never infer ordering or causality from totals, or savings from bytes. \
    Missing prices are unknown. Input not cached includes writes. Groups are exclusive, idle (5+ min) first. \
    Warm misses are a subset of append-only calls above 20k input with under 20% cached and unchanged model settings. \
    They are not necessarily avoidable. Overlap counts requested lines in explicit windows between potential mutations, not proven duplicate results. \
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
        report["review"] = review(&reviewer, &report).await?;
    }
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

async fn review(reviewer: &Agent, report: &Value) -> Result<Value> {
    let (advice, tokens) = reviewer
        .complete_as(
            INSTRUCTIONS,
            &serde_json::to_string(report)?,
            "trace_review",
        )
        .await
        .context("reviewing aggregate trace metrics")?;
    ensure!(
        !advice.trim().is_empty(),
        "trace reviewer returned an empty answer"
    );
    Ok(json!({"suggestions":advice,"tokens":tokens}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn review_asks_for_independent_validation_and_accepts_insufficient_evidence() {
        let mut server = mockito::Server::new_async().await;
        let reviewer = Agent::detached(
            harness_llm::OxenClient::new(server.url(), "test-key", "test"),
            AgentConfig::default(),
            Arc::new(harness_store::HistoryStore::open_in_memory().unwrap()),
            "",
        )
        .unwrap();
        let report = json!({"benchmark":{"current":{"attempts":1,"passed":0}}});
        let (capture, requests) = std::sync::mpsc::channel::<Value>();
        let advice = "Insufficient evidence. Compare a similar successful trace first.";
        let chunk =
            json!({"choices":[{"index":0,"delta":{"content":advice},"finish_reason":"stop"}]});
        let call = server
            .mock("POST", "/chat/completions")
            .with_header("content-type", "text/event-stream")
            .with_body_from_request(move |r| {
                capture
                    .send(serde_json::from_slice(r.body().unwrap()).unwrap())
                    .unwrap();
                format!("data: {chunk}\n\ndata: [DONE]\n\n").into_bytes()
            })
            .expect(1)
            .create_async()
            .await;

        let reply = review(&reviewer, &report).await.unwrap();
        call.assert_async().await;
        assert_eq!(reply["suggestions"], advice);

        let request = requests.try_recv().unwrap();
        assert!(request.get("tools").is_none());
        let messages = request["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1]["role"], "user");
        assert_eq!(messages[1]["content"], report.to_string());
        assert_eq!(messages[0]["role"], "system");
        let system = messages[0]["content"].as_str().unwrap();
        for rule in [
            "root cause",
            "disprove",
            "Reject task-specific shortcuts",
            "different workflow",
            "negative control",
            "held-out",
            "insufficient evidence",
        ] {
            assert!(system.contains(rule), "missing reviewer guidance: {rule}");
        }
    }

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
    #[test]
    fn isolates_hot_misses_and_recoveries_without_exposing_settings() {
        let row = |session, t, model, cached, prefix| {
            json!({
            "event":"model_request","session":session,"epoch_ms":t,"model":model,
            "prefix":prefix, "latency_ms":50, "usage":{"prompt_tokens":30000, "cached_prompt_tokens":cached}
        }).to_string()
        };
        let lines = [
            row("a", 100, "secret", 29000, "first"),
            row("a", 200, "secret", 0, "append_only"),
            row("b", 220, "secret", 0, "append_only"),
            row("a", 300, "secret", 29000, "append_only"),
            row("a", 400, "other", 0, "append_only"),
            row("a", 410, "other", 0, "append_only"),
            row("a", 400000, "other", 0, "append_only"),
            row("a", 401000, "other", 0, "diverged"),
        ]
        .join("\n");
        let report = requests(lines.as_bytes(), 0, None).unwrap();
        let misses = &report["warm_misses"];
        assert_eq!(misses["calls"], 1);
        assert_eq!(misses["input_not_cached"], 30000);
        assert_eq!(misses["under_one_second"], 1);
        assert_eq!(misses["between_hits"], 1);
        assert!(!report.to_string().contains("secret"));
    }
}
