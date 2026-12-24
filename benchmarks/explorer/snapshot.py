"""Rebuild the offline benchmark snapshot from local Harbor jobs and pinned public inputs."""

import argparse
import csv
import gzip
import json
import re
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent
MODEL = "deepseek-ai/DeepSeek-V4.1-Flash"
SUITES = ("deep-swe", "terminal-bench-2.1")
TOOLS = {
    "run_shell",
    "read_file",
    "edit_file",
    "write_file",
    "find_files",
    "search_files",
    "kill_task",
    "task_output",
}
# Only these reviewed pilot filenames can cross from a private trace to the web app.
FILES = {
    "CHANGELOG.md",
    "docs/api.md",
    "docs/api.rst",
    "docs/async.md",
    "docs/quickstart.md",
    "docs/quickstart.rst",
    "httpx/__init__.py",
    "httpx/_decoders.py",
    "httpx/_exceptions.py",
    "httpx/_json_stream.py",
    "httpx/_jsonstream.py",
    "httpx/_models.py",
    "pyproject.toml",
    "regex.txt",
    "run.py",
    "summary.csv",
    "test_run.py",
    "merge_users.py",
    "tests/models/test_json_stream.py",
    "tests/models/test_json_streaming.py",
    "tests/models/test_responses.py",
    "tests/test_api.py",
    "tests/test_convert.py",
    "tomlkit/__init__.py",
    "tomlkit/_types.py",
    "tomlkit/api.py",
    "tomlkit/container.py",
    "tomlkit/convert.py",
    "tomlkit/exceptions.py",
    "tomlkit/items.py",
    "tomlkit/toml_document.py",
}
COMMANDS = {
    "python",
    "python3",
    "git",
    "cat",
    "ls",
    "grep",
    "sed",
    "awk",
    "ruff",
    "find",
    "head",
    "tail",
    "wc",
    "pip",
    "timeout",
    "which",
    "pwd",
    "rm",
    "echo",
    "perl",
    "diff",
}


def target(tool, args):
    if tool == "run_shell":
        command = str(args.get("command", ""))
        if re.search(r"\bpytest\b", command.splitlines()[0] if command else ""):
            return "pytest"
        match = re.match(r"(?:cd /app\s*&&\s*)?([\w-]+)(?:\s+([\w-]+))?", command)
        if match and match[1] in COMMANDS:
            if match[1] == "git" and match[2] in {
                "status",
                "diff",
                "add",
                "log",
                "commit",
                "checkout",
                "branch",
            }:
                return f"git {match[2]}"
            return match[1]
        return "Shell command"
    path = str(args.get("path", "")).removeprefix("/app/")
    return path if path in FILES else ""


def result_label(text):
    if text is None:
        return "No result"
    if text.startswith("tool error"):
        for key, reason in [
            ("missing field `contents`", "Missing contents"),
            ("before editing", "Read required"),
            ("matches", "Ambiguous edit"),
            ("changed on disk", "File changed"),
            ("invalid arguments", "Invalid arguments"),
        ]:
            if key in text:
                return reason
        return "Tool error"
    code = re.match(r"exit_code: (-?\d+)", text)
    return f"Exit {int(code[1])}" if code else "Returned"


def activity(steps):
    rows = []
    for step in steps:
        outputs = {
            o["source_call_id"]: o.get("content")
            for o in (step.get("observation") or {}).get("results", [])
        }
        for call in step.get("tool_calls", []):
            name = call["function_name"]
            name = name if name in TOOLS else "other"
            text = outputs.get(call["tool_call_id"])
            rows.append(
                [
                    int(step["step_id"]),
                    name,
                    target(name, call["arguments"]),
                    result_label(text),
                    len((text or "").encode()),
                ]
            )
    return rows


def read(path):
    return json.loads(path.read_text())


def trace_summary(details, folder):
    path = folder / "agent/trajectory.json"
    raw = read(path) if path.is_file() else {"steps": []}
    rewards = details["verifier_result"]["rewards"]
    counts = [
        rewards.get(k) for k in ("f2p_passed", "f2p_total", "p2p_passed", "p2p_total")
    ]
    # Verifier output is untrusted. Never carry strings into a portable report.
    if not all(type(n) is int and n >= 0 for n in counts):
        counts = [None] * 4
    return {
        "steps": activity(raw["steps"]),
        "rounds": sum(s["source"] == "agent" for s in raw["steps"]),
        "checks": counts,
        "interrupted": bool(details.get("exception_info")),
    }


def traces(jobs, ids):
    out = {}
    for result in sorted(jobs.glob("*/*/result.json")):
        details = read(result)
        key = details["trial_name"]
        if key not in ids:
            continue
        if not (result.parent / "agent/trajectory.json").is_file():
            raise ValueError(f"Missing pilot recording for {key}")
        out[key] = trace_summary(details, result.parent)
    if out.keys() != ids:
        raise ValueError("Incomplete pilot traces")
    return out


def released_trials(path, catalog, info, tasks):
    # The release export includes reused attempts that the trajectory
    # search index may omit. Validate every cell before replacing a snapshot.
    records = defaultdict(dict)
    extra, links = [], {}
    with gzip.open(path, "rt", newline="") as f:
        for r in csv.DictReader(f):
            harness = r["harness"]
            if (
                harness not in info
                or r["model"] != MODEL
                or r["effort"] != "low"
                or r["verdict"] == "infra-excluded"
            ):
                continue
            task = r["benchmark"] + "/" + r["task"]
            group = records[harness, task]
            if (
                r["attempt"] in group
                or r["verdict"] not in ("pass", "fail")
                or r["cost_known"] != "yes"
            ):
                raise ValueError(f"Unexpected scored attempt for {harness} on {task}")
            passed = int(r["verdict"] == "pass")
            prompt, cached, output = [
                int(r[k]) for k in ("input_tokens", "cached_tokens", "output_tokens")
            ]
            if not 0 <= cached <= prompt or output < 0:
                raise ValueError(f"Invalid usage for {harness} on {task}")
            # Exact nanodollars at the same prices as report.Trial.usd.
            group[r["attempt"]] = (
                passed,
                (prompt - cached) * 130 + cached * 2 + output * 590,
            )
            if task in tasks:
                key = r["trial"]
                if key in links:
                    raise ValueError(f"Duplicate public trial {key}")
                extra.append([harness, key, task, passed, prompt, cached, output])
                links[key] = [r["run_id"], int(r["calls"]), r["harness_version"]]
    cells = {}
    for harness, stats in info.items():
        rows = []
        for t in catalog:
            group = records[harness, t["suite"] + "/" + t["task"]]
            if set(group) != {"1", "2", "3"}:
                raise ValueError(
                    f"Incomplete public coverage for {harness} on {t['task']}"
                )
            rows.append([sum(values) for values in zip(*group.values())])
        if (
            sum(r[0] for r in rows) != stats["passes"]
            or len(rows) * 3 != stats["count"]
        ):
            raise ValueError(f"Board totals disagree for {harness}")
        cells[harness] = rows
    return cells, extra, links


def build(folder, release):

    board = read(folder / "board.json")
    metadata = folder / "board/hlb/data"
    benches = read(metadata / "benchmarks.json")["benchmarks"]
    light = read(metadata / "community_light.json")["tasks"]
    catalog = [
        {
            "task": t,
            "suite": b,
            "tag": benches[b]["task_strata"][t],
            "light": t in light[b],
        }
        for b in SUITES
        for t in benches[b]["subsets"]["full"]
    ]
    pilot = []
    for filename in ("pilot.csv", "repeat.csv"):
        with (ROOT.parent / "harbor" / filename).open() as file:
            pilot.extend(r for r in csv.DictReader(file) if r["reward"])
    local = {"oxen", "candidate", "wire-probe", "short-prompt", "repeat"}
    ids = {r["trial"] for r in pilot if r["harness"] in local}
    tasks = {r["task"] for r in pilot}
    official = board["leaderboard"][MODEL]["stages"]["full"]["efforts"]["low"][
        "harnesses"
    ]
    info = {}
    for h in board["config"]["ranked_harnesses"]:
        config = board["config"]["harnesses"][h]
        row = official[h]
        info[h] = {
            "name": "Goose" if h == "goose" else config["display"],
            "logo": config["logo"],
            "version": row["versions"][0],
            "score": row["macro"],
            "cost": row["cost_per_trial"],
            "count": row["n_scored"],
            "passes": row["n_pass"],
            "calls": row["calls_per_trial"],
            "tokens": row["tokens_per_trial"],
            "rank": row["rank"],
        }
    cells, extra, links = released_trials(release, catalog, info, tasks)
    return {
        "date": board["generated_at"][:10],
        "version": board["version"],
        "info": info,
        "catalog": catalog,
        "cells": cells,
        "extra": extra,
        "links": links,
        "traces": traces(folder / "jobs", ids),
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("release", type=Path, help="Official results/trials.csv.gz")
    args = parser.parse_args()
    snapshot = build(args.folder, args.release)
    (ROOT / "src/snapshot.json").write_text(
        json.dumps(snapshot, separators=(",", ":")) + "\n"
    )
