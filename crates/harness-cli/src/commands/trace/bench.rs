//! Compare complete trial sets. Never forward arbitrary JSONL fields to a model.
use std::collections::BTreeMap;
use std::io::BufRead;
use std::path::Path;

use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
struct Header {
    model: String,
    draft_model: Option<String>,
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
            t.estimated_usd.is_none_or(|x| x.is_finite() && x >= 0.0),
            "invalid trial price"
        );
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
    fn totals(&self) -> Result<Value> {
        let rows = self.rows.values();
        let passes = rows.clone().filter(|r| r.passed).count();
        let completed = rows
            .clone()
            .filter(|r| r.passed && r.stop == "completed")
            .count();
        let usd: Option<f64> = rows.clone().map(|r| r.estimated_usd).sum();
        ensure!(
            usd.is_none_or(f64::is_finite),
            "total benchmark price overflow"
        );
        let total = |field: fn(&Trial) -> u64| {
            rows.clone()
                .map(field)
                .try_fold(0u64, u64::checked_add)
                .context("benchmark counter overflow")
        };
        Ok(json!({
            "attempts": self.rows.len(),
            "passed": passes,
            "completed_passes": completed,
            "draft_enabled": self.header.draft_model.is_some(),
            "escalations": rows.clone().filter(|r| r.escalated).count(),
            "rounds": total(|r| u64::from(r.rounds))?,
            "elapsed_ms": total(|r| r.elapsed_ms)?,
            "prompt_tokens": total(|r| r.prompt_tokens)?,
            "completion_tokens": total(|r| r.completion_tokens)?,
            "tool_errors": total(|r| u64::from(r.tool_errors))?,
            "estimated_usd": usd,
            "usd_per_completed_pass": usd.filter(|_| completed > 0).map(|v| v / completed as f64)
        }))
    }

    fn report(&self, baseline: Option<&Run>) -> Result<Value> {
        let mut result = json!({"current": self.totals()?});
        if let Some(old) = baseline {
            ensure!(
                old.header.model == self.header.model
                    && old.header.suite == self.header.suite
                    && old.header.requested_effort == self.header.requested_effort
                    && old.rows.keys().eq(self.rows.keys()),
                "cannot pair different models, effort, suites, tasks or attempts"
            );
            let pairs = old.rows.values().zip(self.rows.values());
            result["baseline"] = old.totals()?;
            result["routing_changed"] = json!(old.header.draft_model != self.header.draft_model);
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
    fn a_different_routing_policy_is_disclosed_and_prices_can_be_unknown() {
        let old = fixture("task", true);
        let new = old
            .replace("\"model\":", "\"draft_model\":\"secret\",\"model\":")
            .replace("\"estimated_usd\":0.1", "\"estimated_usd\":null");
        let report = read(new.as_bytes())
            .unwrap()
            .report(Some(&read(old.as_bytes()).unwrap()))
            .unwrap();
        assert_eq!(report["routing_changed"], true);
        assert!(report["current"]["estimated_usd"].is_null());
        assert!(!report.to_string().contains("secret"));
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
