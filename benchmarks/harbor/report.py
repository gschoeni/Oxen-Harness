"""Compare one DeepSeek V4.1 Flash / low slice. Accept Harbor jobs or the pilot CSV."""

import argparse
import csv
import json
from collections import defaultdict
from pathlib import Path
from statistics import mean
from typing import NamedTuple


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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "inputs", type=Path, nargs="+", help="Pilot CSV or Harbor job directories"
    )
    parser.add_argument("--label", default="oxen", help="Label for all job directories")
    parser.add_argument("--suite", choices=["deep-swe", "terminal-bench-2.1"])
    parser.add_argument(
        "--export", type=Path, help="Write metrics without prompts or traces"
    )
    args = parser.parse_args()
    rows = []
    for path in args.inputs:
        if path.suffix == ".csv":
            rows.extend(read_csv(path))
        else:
            results = sorted(path.glob("*/result.json"))
            if not results or not (path / "result.json").is_file():
                parser.error(f"Expected a finished Harbor job directory at {path}")
            rows.extend(
                from_result(args.label, json.loads(p.read_text())) for p in results
            )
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


if __name__ == "__main__":
    main()
