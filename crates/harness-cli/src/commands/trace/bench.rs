//! Compare complete trial sets. Never forward arbitrary JSONL fields to a model.
use std::collections::BTreeMap;
use std::io::BufRead;
use std::path::Path;

use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize, PartialEq)]
struct Header {
    model: String,
    suite: String,
    requested_effort: Option<String>,
    tasks: usize,
    attempts_per_task: usize,
}

#[derive(Deserialize)]
struct Trial {
    task: String,
    attempt: usize,
    passed: bool,
    stop: String,
    rounds: u32,
    #[serde(default)]
    escalated: bool,
    elapsed_ms: u64,
    tool_errors: u32,
    prompt_tokens: u64,
    completion_tokens: u64,
    estimated_usd: Option<f64>,
}

struct Run {
    header: Header,
    rows: BTreeMap<(String, usize), Trial>,
}

fn read(input: impl BufRead) -> Result<Run> {
    let mut lines = input.lines();
    let header: Header = serde_json::from_str(&lines.next().context("missing eval header")??)?;
    ensure!(
        header.tasks > 0 && (1..=10).contains(&header.attempts_per_task),
        "invalid eval dimensions"
    );
    let mut rows = BTreeMap::new();
    let mut summary = false;
    for line in lines {
        ensure!(!summary, "unexpected row after summary");
        let row: Value = serde_json::from_str(&line?)?;
        if let Some(totals) = row.get("summary") {
            ensure!(
                totals["attempts"] == rows.len(),
                "summary attempt count mismatch"
            );
            summary = true;
            continue;
        }
        let t: Trial = serde_json::from_value(row)?;
        ensure!(
            (1..=header.attempts_per_task).contains(&t.attempt),
            "invalid attempt number"
        );
        ensure!(
            rows.insert((t.task.clone(), t.attempt), t).is_none(),
            "duplicate trial"
        );
    }
    ensure!(
        summary
            && header.tasks.checked_mul(header.attempts_per_task) == Some(rows.len())
            && rows
                .keys()
                .map(|(id, _)| id)
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                == header.tasks,
        "incomplete benchmark. Provide the full eval JSONL including the summary"
    );
    Ok(Run { header, rows })
}

impl Run {
    fn totals(&self) -> Value {
        let rows = self.rows.values();
        let passes = rows.clone().filter(|r| r.passed).count();
        let completed = rows
            .clone()
            .filter(|r| r.passed && r.stop == "completed")
            .count();
        let usd: Option<f64> = rows.clone().map(|r| r.estimated_usd).sum();
        json!({"attempts":self.rows.len(),"passed":passes,"completed_passes":completed,
            "escalations":rows.clone().filter(|r|r.escalated).count(),
            "rounds":rows.clone().map(|r|r.rounds as u64).sum::<u64>(),
            "elapsed_ms":rows.clone().map(|r|r.elapsed_ms as u128).sum::<u128>(),
            "prompt_tokens":rows.clone().map(|r|r.prompt_tokens as u128).sum::<u128>(),
            "completion_tokens":rows.clone().map(|r|r.completion_tokens as u128).sum::<u128>(),
            "tool_errors":rows.map(|r|r.tool_errors as u64).sum::<u64>(),
            "estimated_usd":usd,
            "usd_per_completed_pass":usd.filter(|_|completed>0).map(|v|v/completed as f64)})
    }
    fn report(&self, baseline: Option<&Run>) -> Result<Value> {
        let mut result = json!({"current":self.totals()});
        if let Some(old) = baseline {
            ensure!(
                old.header == self.header && old.rows.keys().eq(self.rows.keys()),
                "cannot pair different models, effort, suites, tasks or attempts"
            );
            let pairs = old.rows.values().zip(self.rows.values());
            result["baseline"] = old.totals();
            result["new_passes"] =
                json!(pairs.clone().filter(|(a, b)| !a.passed && b.passed).count());
            result["regressions"] = json!(pairs.filter(|(a, b)| a.passed && !b.passed).count());
        }
        Ok(result)
    }
}

pub(super) fn compare(current: &Path, baseline: Option<&Path>) -> Result<Value> {
    let load = |p: &Path| -> Result<Run> {
        let file = std::fs::File::open(p).with_context(|| format!("opening {}", p.display()))?;
        read(std::io::BufReader::new(file)).with_context(|| format!("parsing {}", p.display()))
    };
    load(current)?.report(baseline.map(load).transpose()?.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(task: &str, passed: bool) -> String {
        format!(
            "{}\n{}\n{}\n",
            json!({"model":"secret","suite":"test","tasks":1,"attempts_per_task":1}),
            json!({"task":task,"attempt":1,"stop":"completed","passed":passed,
            "rounds":3,"tool_errors":1,"prompt_tokens":100,"completion_tokens":20,"elapsed_ms":140,
            "estimated_usd":0.1,"private":"secret"}),
            json!({"summary":{"attempts":1,"secret":"secret"}})
        )
    }

    #[test]
    fn only_matching_complete_trials_are_compared_and_strings_stay_local() {
        let parse = |name, pass| read(fixture(name, pass).as_bytes()).unwrap();
        let current = parse("secret-task", true);
        assert!(read("{}".as_bytes()).is_err());
        assert!(current.report(Some(&parse("other", true))).is_err());
        let result = current.report(Some(&parse("secret-task", false))).unwrap();
        assert_eq!(result["new_passes"], 1);
        assert_eq!(result["current"]["completed_passes"], 1);
        assert!(!result.to_string().contains("secret"));
    }
}
