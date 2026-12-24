"""Compare one DeepSeek V4.1 Flash / low slice. Accept Harbor jobs or the pilot CSV."""

import argparse
import csv
import hashlib
import json
import os
import re
import sys
import tempfile
from collections import defaultdict
from datetime import datetime
from pathlib import Path
from statistics import mean
from typing import NamedTuple

ROOT = Path(__file__).resolve().parent


class Trial(NamedTuple):
    harness: str
    trial: str
    task: str
    reward: int | None
    prompt: int | None
    cached: int | None
    output: int | None

    def usd(self):
        # One common reference price for the pilot, independent of provider discounts.
        if self.prompt is None or self.cached is None or self.output is None:
            return None
        if not 0 <= self.cached <= self.prompt or self.output < 0:
            raise ValueError(f"Inconsistent token usage in {self.trial}")
        return (
            (self.prompt - self.cached) * 0.13
            + self.cached * 0.002
            + self.output * 0.59
        ) / 1e6


def from_result(label, result):
    model = ((result.get("agent_info") or {}).get("model_info") or {}).get("name")
    if model and model != "deepseek-v4-1-flash":
        raise ValueError(f"Unexpected model {model} for the pilot")
    suite, task = result["task_name"].split("/", 1)
    suite = {"datacurve": "deep-swe", "terminal-bench": "terminal-bench-2.1"}.get(
        suite, suite
    )
    rewards = (result.get("verifier_result") or {}).get("rewards") or {}
    reward = rewards.get("reward") if result.get("reward_valid") else None
    if reward not in (0, 1, None):
        raise ValueError(f"Non-binary reward for {task}")
    usage = result.get("agent_result") or {}
    return Trial(
        label,
        result["trial_name"],
        f"{suite}/{task}",
        None if reward is None else int(reward),
        usage.get("n_input_tokens"),
        usage.get("n_cache_tokens"),
        usage.get("n_output_tokens"),
    )


def summarize(rows, tasks=None):
    groups = {name: [] for name in (tasks or {r.task for r in rows})}
    scored = [r for r in rows if r.reward is not None]
    for r in scored:
        groups[r.task].append(r)

    def macro(metric):
        suites = defaultdict(list)
        for name, trials in groups.items():
            values = [metric(r) for r in trials]
            if not values or None in values:
                return None
            suites[name.split("/")[0]].append(mean(values))
        return mean(map(mean, suites.values())) if suites else None

    return {
        "passes": sum(r.reward for r in scored),
        "scored": len(scored),
        "ungraded": len(rows) - len(scored),
        "score": macro(lambda r: r.reward),
        "output": macro(lambda r: r.output),
        "usd": macro(Trial.usd),
    }


def read_csv(path):
    with path.open(newline="") as stream:
        for row in csv.DictReader(stream):
            yield Trial(
                row["harness"],
                row["trial"],
                row["task"],
                *(int(row[k]) if row[k] else None for k in Trial._fields[3:]),
            )


def update_bench(jobs):
    """One idempotent, portable report per set of trials, independent of input order."""
    sys.path.insert(0, str(ROOT.parent))
    try:
        from explorer.snapshot import trace_summary
    finally:
        sys.path.pop(0)

    known = {r.task for r in read_csv(ROOT / "pilot.csv")}
    rows, traces = [], {}
    finished = []
    comparable = True
    for row, path, result in sorted(jobs, key=lambda entry: entry[0].trial):
        finished.append(datetime.fromisoformat(result["finished_at"]))
        agent = result.get("agent_info") or {}
        metadata = (result.get("agent_result") or {}).get("metadata") or {}
        # Only public task identifiers and Harbor's generated trial suffixes
        # can enter a shareable trace. Other tasks contribute counts only.
        slug = row.task.split("/")[-1]
        if row.task not in known or not re.fullmatch(
            re.escape(slug) + r"__[a-zA-Z0-9_-]{1,24}", row.trial
        ):
            comparable = False
            continue
        comparable &= (
            agent.get("name") == "oxen-harness"
            and (agent.get("model_info") or {}).get("name") == "deepseek-v4-1-flash"
            and metadata.get("reasoning_effort") == "low"
        )
        if row.reward is None or row.usd() is None:
            comparable = False
            continue
        rows.append(list(row[1:]))
        traces[row.trial] = trace_summary(result, path.parent)

    trials = [r for r, _, _ in jobs]
    identity = json.dumps(sorted(r.trial for r in trials)).encode()
    key = "harbor-" + hashlib.sha256(identity).hexdigest()[:20]
    report = {
        "id": key,
        "kind": "harbor",
        "at": int(max(finished).timestamp() * 1000),
        "comparable": comparable,
        "rows": rows,
        "traces": traces,
        "summary": summarize(trials),
    }
    print(f"Oxen Bench updated · {publish_report(report)}", file=sys.stderr)


def publish_report(report):
    """Replace a single result set atomically while Bench is reading it."""
    key = report["id"]
    folder = Path(os.environ.get("OXEN_BENCH_DIR") or ROOT / "runs")
    folder.mkdir(parents=True, exist_ok=True)
    destination = folder / (key + ".json")
    payload = json.dumps(report, separators=(",", ":"), allow_nan=False) + "\n"
    if not destination.exists() or destination.read_text() != payload:
        with tempfile.TemporaryDirectory(dir=folder) as staging:
            temp = Path(staging) / "report"
            temp.write_text(payload)
            temp.replace(destination)
    return destination


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "inputs", type=Path, nargs="+", help="Pilot CSV or Harbor job directories"
    )
    parser.add_argument("--label", default="oxen", help="Label for all job directories")
    parser.add_argument("--suite", choices=["deep-swe", "terminal-bench-2.1"])
    parser.add_argument(
        "--no-bench", action="store_true", help="Skip the Oxen Bench report"
    )
    parser.add_argument(
        "--export", type=Path, help="Write metrics without prompts or traces"
    )
    args = parser.parse_args(argv)
    rows, jobs = [], []
    for path in args.inputs:
        if path.suffix == ".csv":
            rows.extend(read_csv(path))
        else:
            results = sorted(path.glob("*/result.json"))
            result_path = path / "result.json"
            job = json.loads(result_path.read_text()) if result_path.is_file() else {}
            if not results or not job.get("finished_at"):
                parser.error(f"Expected a finished Harbor job directory at {path}")
            if len(results) != job.get("n_total_trials", len(results)):
                parser.error(f"Trial count does not match the Harbor job at {path}")
            for p in results:
                result = json.loads(p.read_text())
                if not result.get("finished_at"):
                    parser.error(f"Expected a finished Harbor trial at {p}")
                row = from_result(args.label, result)
                rows.append(row)
                if not args.suite or row.task.startswith(args.suite + "/"):
                    jobs.append((row, p, result))
    if args.suite:
        rows = [r for r in rows if r.task.startswith(args.suite + "/")]
    if not rows:
        parser.error("No trials for the requested slice")
    if len({(r.harness, r.trial) for r in rows}) != len(rows):
        parser.error("Duplicate trial")
    tasks = {r.task for r in rows}
    for harness in sorted({r.harness for r in rows}):
        stats = summarize([r for r in rows if r.harness == harness], tasks)
        print(harness, json.dumps(stats))
    if args.export:
        with args.export.open("x", newline="") as stream:
            writer = csv.writer(stream, lineterminator="\n")
            writer.writerow(Trial._fields)
            writer.writerows(sorted(rows))
    if jobs and not args.no_bench:
        update_bench(jobs)


if __name__ == "__main__":
    main()
