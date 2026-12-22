//! Repeated, independently graded editing tasks. The model gets a fresh
//! file-only workspace and never receives the verifier or the expected files.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use harness_agent::{Agent, AgentConfig, AgentEvent, RoundBudget, SessionBudget, TurnStop};
use harness_local::source::ModelPricing;
use harness_store::{HistoryStore, SessionMeta};
use harness_tools::Workspace;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{endpoint, spend, theme::Ui, Args};

#[cfg(test)]
mod tests;

#[derive(Debug, clap::Args)]
pub(crate) struct EvalArgs {
    /// Run one task ID or "all" with the selected model. Hosted calls use credits.
    #[arg(long, value_name = "TASK")]
    run: Option<String>,
    /// Independent attempts per task (1–10).
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u8).range(1..=10))]
    attempts: u8,
    /// Request a fixed reasoning effort from the model.
    #[arg(long)]
    effort: Option<String>,
}

type Files = BTreeMap<String, String>;

#[derive(Deserialize)]
struct Task {
    id: String,
    prompt: String,
    before: Files,
    after: Files,
}

fn catalog() -> Result<Vec<Task>> {
    let mut tasks = include_str!("tasks.jsonl")
        .lines()
        .enumerate()
        .map(|(i, line)| {
            serde_json::from_str(line).with_context(|| format!("reading eval task {}", i + 1))
        })
        .collect::<Result<Vec<Task>>>()?;
    // Generate the long file here so the reviewed fixture stays small.
    let table = |changed: &[usize]| {
        let text = (1..=1000)
            .map(|i| {
                let value = if changed.contains(&i) { "on" } else { "off" };
                format!("k{i}={value}\n")
            })
            .collect();
        [("settings.txt".into(), text)].into()
    };
    tasks.push(Task {
        id: "sparse-table".into(),
        prompt: "In settings.txt change k12, k413 and k992 to on. Keep all other keys untouched."
            .into(),
        before: table(&[]),
        after: table(&[12, 413, 992]),
    });
    Ok(tasks)
}

fn seed(root: &Path, files: &Files) -> Result<()> {
    let workspace = Workspace::new(root)?;
    for (name, content) in files {
        let path = workspace.resolve(name)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        fs::write(&path, content).with_context(|| format!("seeding {}", path.display()))?;
    }
    Ok(())
}

impl Task {
    fn passes(&self, root: &Path) -> Result<bool> {
        let mut expected: BTreeMap<_, _> = self
            .before
            .iter()
            .chain(&self.after)
            .map(|(name, text)| (root.join(name), text))
            .collect();
        let mut dirs = vec![root.to_owned()];
        // Include hidden files and reject links. A gitignore-aware search
        // could miss collateral damage or follow a link outside this trial.
        while let Some(dir) = dirs.pop() {
            for entry in
                fs::read_dir(&dir).with_context(|| format!("checking {}", dir.display()))?
            {
                let entry = entry?;
                let kind = entry.file_type()?;
                let path = entry.path();
                if kind.is_dir() {
                    dirs.push(path);
                    continue;
                }
                let Some(text) = expected.remove(&path) else {
                    return Ok(false);
                };
                if !kind.is_file()
                    || entry.metadata()?.len() != text.len() as u64
                    || fs::read(&path).with_context(|| format!("grading {}", path.display()))?
                        != text.as_bytes()
                {
                    return Ok(false);
                }
            }
        }
        Ok(expected.is_empty())
    }
}

#[derive(Default, Serialize)]
struct Metrics {
    tool_calls: usize,
    tool_sequence: Vec<String>,
    tool_errors: usize,
    repeated_reads: usize,
    compactions: usize,
    #[serde(skip)]
    reads: HashSet<String>,
}

impl Metrics {
    fn observe(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::ToolStart {
                name, arguments, ..
            } => {
                self.tool_calls += 1;
                self.tool_sequence.push(name.clone());
                if name == harness_tools::READ_FILE_TOOL {
                    if let Ok(mut args) = serde_json::from_str::<Value>(arguments) {
                        args.sort_all_objects();
                        if !self.reads.insert(args.to_string()) {
                            self.repeated_reads += 1;
                        }
                    }
                }
            }
            AgentEvent::ToolEnd { name, result, .. } => {
                if result.starts_with("tool error:") {
                    self.tool_errors += 1;
                } else if matches!(
                    name.as_str(),
                    harness_tools::EDIT_FILE_TOOL | harness_tools::WRITE_FILE_TOOL
                ) {
                    self.reads.clear();
                }
            }
            AgentEvent::Compacted { .. } => self.compactions += 1,
            _ => {}
        }
    }
}

#[derive(Serialize)]
struct Trial<'a> {
    task: &'a str,
    attempt: u8,
    passed: bool,
    stop: &'static str,
    elapsed_ms: u128,
    rounds: u32,
    #[serde(flatten)]
    usage: TrialUsage,
    #[serde(flatten)]
    metrics: Metrics,
}

#[derive(Serialize)]
struct TrialUsage {
    prompt_tokens: usize,
    completion_tokens: usize,
    cached_tokens: usize,
    cache_write_tokens: usize,
    estimated_usd: Option<f64>,
}

/// Include compaction calls and bill each answering model at its own rate.
/// Mixing known and unknown prices would understate the cost of a pass.
fn trial_usage(
    store: &HistoryStore,
    session: &str,
    rates: &BTreeMap<String, ModelPricing>,
) -> Result<TrialUsage> {
    let rows = store.usage_for_tree_by_model(session)?;
    let spend = spend::price_rows_with(&rows, !rates.is_empty(), |model| rates.get(model).copied());
    Ok(TrialUsage {
        prompt_tokens: spend.prompt_tokens,
        completion_tokens: spend.completion_tokens,
        cached_tokens: rows
            .iter()
            .map(|r| r.cached_prompt_tokens.max(0) as usize)
            .sum(),
        cache_write_tokens: rows
            .iter()
            .map(|r| r.cache_write_tokens.max(0) as usize)
            .sum(),
        estimated_usd: match spend.price {
            spend::Price::Priced(usd) if !rows.is_empty() => Some(usd),
            _ => None,
        },
    })
}

async fn trial<'a>(
    task: &'a Task,
    endpoint: &endpoint::Endpoint,
    effort: Option<&str>,
    rates: &BTreeMap<String, ModelPricing>,
    attempt: u8,
) -> Result<Trial<'a>> {
    let dir = tempfile::tempdir().context("creating trial workspace")?;
    seed(dir.path(), &task.before)?;
    let workspace = Workspace::new(dir.path())?;
    // Fixed built-ins only. No user extensions, real shell, external
    // services or execution of the model's generated code.
    let tools = endpoint::editing_tools(&workspace, false);
    let config = AgentConfig {
        model: endpoint.model.clone(),
        // The random temp directory would invalidate the cache every trial.
        system_prompt: Some(endpoint::coding_prompt(Path::new("."), &tools)),
        context_window: endpoint.context_window,
        max_output_tokens: Some(2048),
        reasoning_effort: effort.map(str::to_owned),
        round_budget: Some(RoundBudget {
            wrap_up_at: 9,
            stop_at: 12,
        }),
        budget: Some(SessionBudget::new(60_000)),
        ..AgentConfig::default()
    };
    let history = Arc::new(HistoryStore::open_in_memory()?);
    let session = history.create_session(&SessionMeta {
        model: endpoint.model.clone(),
        ..Default::default()
    })?;
    let mut agent = Agent::new(
        endpoint.client.clone(),
        tools,
        history.clone(),
        session,
        config,
    )?;
    let prompt = format!(
        "{} Change only the requested files. Preserve all other bytes including whitespace \
         and line endings. New text files end in a single newline. Do not create extra files.",
        task.prompt
    );
    let mut metrics = Metrics::default();
    let start = Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(180),
        agent.run_turn(prompt, |e| metrics.observe(e)),
    )
    .await;
    let timed_out = result.is_err();
    let stop = match result {
        Err(_) => "timeout",
        Ok(turn) => {
            turn?;
            match agent.turn_stop() {
                None => "completed",
                Some(TurnStop::ToolLoop) => "tool_loop",
                Some(TurnStop::RoundBudget(_)) => "round_budget",
                Some(TurnStop::SessionBudget | TurnStop::TreeBudget) => "token_budget",
            }
        }
    };
    let passed = !timed_out && task.passes(dir.path())?;
    let elapsed_ms = start.elapsed().as_millis();
    let mut usage = trial_usage(&history, agent.session_id(), rates)?;
    if timed_out {
        // A cancelled stream can be missing billed tokens.
        usage.estimated_usd = None;
    }
    Ok(Trial {
        task: &task.id,
        attempt,
        passed,
        stop,
        elapsed_ms,
        rounds: agent.rounds_last_turn(),
        usage,
        metrics,
    })
}

#[derive(Default)]
struct Totals {
    tasks: usize,
    first_passes: usize,
    any_passes: usize,
    all_passes: usize,
    passed: usize,
    completed_passes: usize,
    stops: BTreeMap<&'static str, usize>,
    prompt_tokens: usize,
    completion_tokens: usize,
    cached_tokens: usize,
    cache_write_tokens: usize,
    elapsed_ms: u128,
    repeated_reads: usize,
    tool_errors: usize,
    attempts: usize,
    cost: f64,
    missing_cost: bool,
}

impl Totals {
    fn add(&mut self, trials: &[Trial<'_>]) {
        let Some(first) = trials.first() else { return };
        self.tasks += 1;
        self.first_passes += usize::from(first.passed);
        self.any_passes += usize::from(trials.iter().any(|t| t.passed));
        self.all_passes += usize::from(trials.iter().all(|t| t.passed));
        self.attempts += trials.len();
        for trial in trials {
            self.passed += usize::from(trial.passed);
            self.completed_passes += usize::from(trial.passed && trial.stop == "completed");
            *self.stops.entry(trial.stop).or_default() += 1;
            self.prompt_tokens += trial.usage.prompt_tokens;
            self.completion_tokens += trial.usage.completion_tokens;
            self.cached_tokens += trial.usage.cached_tokens;
            self.cache_write_tokens += trial.usage.cache_write_tokens;
            self.elapsed_ms += trial.elapsed_ms;
            self.repeated_reads += trial.metrics.repeated_reads;
            self.tool_errors += trial.metrics.tool_errors;
            match trial.usage.estimated_usd {
                Some(value) => self.cost += value,
                None => self.missing_cost = true,
            }
        }
    }

    fn report(&self) -> Value {
        let cost = (!self.missing_cost).then_some(self.cost);
        json!({
            "tasks": self.tasks,
            "attempts": self.attempts,
            "passed": self.passed,
            "completed_passes": self.completed_passes,
            "stops": self.stops,
            "elapsed_ms": self.elapsed_ms,
            "prompt_tokens": self.prompt_tokens,
            "completion_tokens": self.completion_tokens,
            "cached_tokens": self.cached_tokens,
            "cache_write_tokens": self.cache_write_tokens,
            "repeated_reads": self.repeated_reads,
            "tool_errors": self.tool_errors,
            "first_passes": self.first_passes,
            "any_passes": self.any_passes,
            "all_passes": self.all_passes,
            "estimated_usd": cost,
            "estimated_usd_per_pass": cost.filter(|_| self.passed > 0).map(|n| n / self.passed as f64),
        })
    }
}

pub(crate) async fn run(args: &Args, eval: EvalArgs, ui: &Ui) -> Result<()> {
    let tasks = catalog()?;
    let mut out = std::io::stdout();
    let Some(selection) = eval.run else {
        for task in tasks {
            writeln!(out, "{}\t{}", task.id, task.prompt)?;
        }
        return Ok(());
    };
    let selected: Vec<_> = tasks
        .iter()
        .filter(|t| selection == "all" || t.id == selection)
        .collect();
    ensure!(
        !selected.is_empty(),
        "unknown task {selection}. Run oxen-harness eval to list task IDs."
    );
    let endpoint = endpoint::resolve_endpoint(args, None, false, ui).await;
    let rates = if harness_llm::host_from_base_url(endpoint.client.base_url()) == "hub.oxen.ai" {
        harness_local::rates::load()
    } else {
        BTreeMap::new()
    };
    writeln!(
        out,
        "{}",
        json!({
            "suite": "editing-v1",
            "model": endpoint.model,
            "requested_effort": eval.effort,
            "tasks": selected.len(),
            "attempts_per_task": eval.attempts,
            "rates": rates.get(&endpoint.model)
        })
    )?;
    let mut totals = Totals::default();
    for task in selected {
        let mut trials = Vec::with_capacity(eval.attempts as usize);
        for attempt in 1..=eval.attempts {
            let result = trial(task, &endpoint, eval.effort.as_deref(), &rates, attempt)
                .await
                .with_context(|| format!("evaluating {} attempt {attempt}", task.id))?;
            writeln!(out, "{}", serde_json::to_string(&result)?)?;
            trials.push(result);
        }
        totals.add(&trials);
    }
    writeln!(out, "{}", json!({"summary":totals.report()}))?;
    if totals.passed < totals.attempts {
        bail!(
            "{} of {} editing attempts failed verification",
            totals.attempts - totals.passed,
            totals.attempts
        );
    }
    Ok(())
}
