"""Prepare, run and inspect the pinned Oxen Bench evaluation."""

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time
import tomllib
from concurrent import futures
from datetime import datetime
from functools import cache
from pathlib import Path
from urllib.parse import quote
from urllib.request import urlopen

import report

ROOT = report.ROOT
EXPLORER = ROOT.parent / "explorer"
SOURCES = {
    "terminal-bench-2.1": (
        "harbor-framework/terminal-bench-2-1",
        "d49e28f1e4ddd13d289e85a5f312a66750951932",
    ),
    "deep-swe": ("datacurve-ai/deep-swe", "0b9fabbb63b9104d678fe965e1632f2dd9eaa2ea"),
}
# Outside the scope of this evaluation. Keep coverage explicit in every report.
EXCLUDED = {
    "crack-7z-hash",
    "password-recovery",
    "feal-differential-cryptanalysis",
    "feal-linear-cryptanalysis",
    "break-filter-js-from-html",
    "vulnerable-secret",
    "dna-assembly",
    "dna-insert",
    "protein-assembly",
}
MODEL = "deepseek-v4-1-flash"


@cache
def catalog():
    records = json.loads((EXPLORER / "src/snapshot.json").read_text())["catalog"]
    tasks = {r["task"]: r["suite"] for r in records}
    if len(tasks) != 195 or len(records) != 195 or not EXCLUDED.issubset(tasks):
        raise ValueError(
            "Unexpected task catalog. Review the pinned suite before running."
        )
    return tasks


def eligible():
    return {t: s for t, s in catalog().items() if t not in EXCLUDED}


def job_name(batch, attempt, task):
    if not re.fullmatch("[a-z0-9-]{1,32}", batch):
        raise ValueError(
            "Choose a batch ID of up to 32 lowercase letters, digits or hyphens"
        )
    return f"{batch}a{attempt}_{task}"


def completed(job, task, suite):
    """Return None while running, False on ungraded data or the verified row."""
    header = job / "result.json"
    if not header.is_file():
        return None
    result = json.loads(header.read_text())
    if not result.get("finished_at"):
        return None
    paths = list(job.glob("*/result.json"))
    if result.get("n_total_trials") != 1 or len(paths) != 1:
        return False
    path = paths[0]
    trial = json.loads(path.read_text())
    agent = trial.get("agent_info") or {}
    metadata = (trial.get("agent_result") or {}).get("metadata") or {}
    if (
        not trial.get("finished_at")
        or agent.get("name") != "oxen-harness"
        or (agent.get("model_info") or {}).get("name") != MODEL
        or metadata.get("reasoning_effort") != "low"
        or not re.fullmatch(
            re.escape(task) + r"__[A-Za-z0-9_-]{1,24}", path.parent.name
        )
        or trial["trial_name"] != path.parent.name
    ):
        return False
    row = report.from_result("oxen", trial)
    if row.task != f"{suite}/{task}" or row.reward is None or row.usd() is None:
        return False
    return row, path, trial


def publish(jobs, batch, attempts):
    sys.path.insert(0, str(ROOT.parent))
    try:
        from explorer.snapshot import trace_summary
    finally:
        sys.path.pop(0)
    pending, ungraded, rows, traces, times = [], [], [], {}, []
    for task, suite in eligible().items():
        for attempt in range(1, attempts + 1):
            job = jobs / job_name(batch, attempt, task)
            if not job.exists():
                continue
            data = completed(job, task, suite)
            times.append(job.stat().st_mtime)
            if data is None:
                pending.append(task)
            elif data is False:
                ungraded.append(task)
            else:
                row, path, trial = data
                if row.trial in traces:
                    raise ValueError(f"Duplicate Harbor trial: {row.trial}")
                times.append(datetime.fromisoformat(trial["finished_at"]).timestamp())
                traces[row.trial] = trace_summary(trial, path.parent)
                rows.append(list(row[1:]))
    if not times:
        raise ValueError(f"No matching jobs for {batch} in {jobs}")
    record = {
        "id": "harbor-" + hashlib.sha256(("suite:" + batch).encode()).hexdigest()[:20],
        "kind": "harbor",
        "at": int(max(times) * 1000),
        "comparable": False,
        "batch": {
            "attempts": attempts,
            "excluded": sorted(EXCLUDED),
            "pending": sorted(pending),
            "ungraded": sorted(ungraded),
        },
        "summary": {
            "scored": len(rows),
            "passes": sum(r[2] for r in rows),
            "ungraded": len(ungraded),
        },
        "rows": rows,
        "traces": traces,
    }
    report.publish_report(record)
    return record


def blob_id(data):
    return hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest()


def download(url):
    for attempt in range(4):
        try:
            with urlopen(url, timeout=45) as response:
                return response.read()
        except OSError:
            if attempt == 3:
                raise
            time.sleep(2**attempt)


def fetch_task(directory, task, suite, tree):
    repo, revision = SOURCES[suite]
    for entry in tree:
        path = entry["path"]
        if (
            not path.startswith(f"tasks/{task}/")
            or entry["type"] != "blob"
            or "/solution/" in path
        ):
            continue
        if ".." in Path(path).parts or entry["mode"] not in ("100644", "100755"):
            raise ValueError(f"Unexpected task file {path}")
        target = directory / path.removeprefix("tasks/")
        if not target.resolve().is_relative_to(directory.resolve()):
            raise ValueError(f"Unexpected destination for {path}")
        data = (
            target.read_bytes()
            if target.exists()
            else download(
                f"https://raw.githubusercontent.com/{repo}/{revision}/{quote(path)}"
            )
        )
        if blob_id(data) != entry["sha"]:
            raise ValueError(
                f"Git blob mismatch at {target}. Use a clean task directory."
            )
        if not target.exists():
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(data)
            if entry["mode"] == "100755":
                target.chmod(0o700)
    if not (directory / task / "task.toml").is_file():
        raise ValueError(f"No task definition for {task}")


def prepare(directory):
    for suite, (repo, revision) in SOURCES.items():
        data = json.loads(
            download(
                f"https://api.github.com/repos/{repo}/git/trees/{revision}?recursive=1"
            )
        )
        if data["sha"] != revision or data["truncated"]:
            raise ValueError(f"Incomplete task listing for {repo}")
        tasks = [task for task, s in eligible().items() if s == suite]
        with futures.ThreadPoolExecutor(max_workers=8) as pool:
            for work in [
                pool.submit(fetch_task, directory, t, suite, data["tree"])
                for t in tasks
            ]:
                work.result()
        print(f"{suite}: verified {len(tasks)} tasks at {revision}", flush=True)


def planned(jobs, batch, attempts):
    # Interleave benchmarks so even a budget-limited pass covers both.
    groups = [[t for t, s in eligible().items() if s == suite] for suite in SOURCES]
    order = [
        group[i]
        for i in range(max(map(len, groups)))
        for group in groups
        if i < len(group)
    ]
    return [
        (n, t)
        for n in range(1, attempts + 1)
        for t in order
        if not (jobs / job_name(batch, n, t)).exists()
    ]


def run_one(args, attempt, task, port, token):
    name = job_name(args.batch, attempt, task)
    offline = catalog()[task] == "deep-swe"
    folder = (args.tasks / task).resolve()
    image = tomllib.loads((folder / "task.toml").read_text())["environment"][
        "docker_image"
    ]
    cleanup = (
        args.clean_images
        and subprocess.run(
            ["docker", "image", "inspect", image], capture_output=True, check=False
        ).returncode
        != 0
    )
    env = os.environ.copy()
    env.pop("OXEN_API_KEY", None)
    env.pop("DOCKER_DEFAULT_PLATFORM", None)
    if not offline:
        env["DOCKER_DEFAULT_PLATFORM"] = "linux/amd64"
    host = "127.0.0.1" if offline else "host.docker.internal"
    env.update(
        PYTHONPATH=str(ROOT),
        OXEN_HARBOR_KEY=token,
        OXEN_HARBOR_URL=f"http://{host}:{port}/{name}/v1",
        OXEN_HARBOR_REASONING_EFFORT="low",
        OXEN_HARBOR_CONTEXT_WINDOW="1048576",
        OXEN_HARBOR_MAX_OUTPUT_TOKENS="262144",
    )
    cmd = [
        "harbor",
        "run",
        "-p",
        str(folder),
        "-a",
        "relay:OfflineOxen" if offline else "oxen:Oxen",
        "-m",
        MODEL,
        "--job-name",
        name,
        "--no-force-build",
        "--max-retries",
        "0",
        "-n",
        "1",
        "--jobs-dir",
        str(args.jobs.resolve()),
        "--quiet",
    ]
    print(f"Starting {name}", flush=True)
    with (args.jobs / (name + ".log")).open("a") as log:
        result = subprocess.run(
            cmd, env=env, stdout=log, stderr=subprocess.STDOUT, check=False
        )
        if (
            cleanup
            and subprocess.run(
                ["docker", "image", "rm", image],
                stdout=log,
                stderr=subprocess.STDOUT,
                check=False,
            ).returncode
        ):
            print(f"Image cleanup failed for {name}. See {log.name}", file=sys.stderr)
        if result.returncode or not (args.jobs / name / "result.json").is_file():
            print(
                f"Harbor exited {result.returncode} for {name}. See {log.name}",
                file=sys.stderr,
            )
            return False
    return True


def execute(args):
    import fcntl

    from meter import Ledger, serve

    jobs = args.jobs
    if (
        not os.environ.get("OXEN_API_KEY")
        or not Path(os.environ.get("OXEN_HARBOR_BINARY", "")).is_file()
    ):
        raise ValueError(
            "Set OXEN_API_KEY and OXEN_HARBOR_BINARY as described in the benchmark README"
        )
    queue = planned(jobs, args.batch, args.attempts)
    for _, task in queue:
        if not (args.tasks / task / "task.toml").is_file():
            raise ValueError(f"Prepare the task directory first. Missing {task}")
    jobs.mkdir(parents=True, exist_ok=True)
    with (jobs / (args.batch + ".lock")).open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        ledger = Ledger(jobs / (args.batch + ".jsonl"), args.budget_usd)
        with (
            serve(ledger) as (port, token),
            futures.ThreadPoolExecutor(max_workers=args.workers) as pool,
        ):
            pending = set()
            failed = False
            while pending or queue:
                while (
                    queue
                    and len(pending) < args.workers
                    and not ledger.exhausted.is_set()
                ):
                    if shutil.disk_usage(jobs).free < 16 * 1024**3:
                        raise RuntimeError(
                            "Less than 16 GiB free. Resume after making space."
                        )
                    n, t = queue.pop(0)
                    pending.add(pool.submit(run_one, args, n, t, port, token))
                if not pending:
                    break
                done, pending = futures.wait(
                    pending, timeout=15, return_when=futures.FIRST_COMPLETED
                )
                for work in done:
                    failed |= not work.result()
                if any(jobs.glob(args.batch + "a*_*" + "/result.json")):
                    data = publish(jobs, args.batch, args.attempts)
                    if done:
                        print(
                            data["summary"],
                            f"Estimated USD including reservations {ledger.spent:.3f}",
                            flush=True,
                        )
            if ledger.exhausted.is_set():
                raise RuntimeError(
                    "Stopped at the spending limit. Existing jobs and grades were retained."
                )
            if failed:
                raise RuntimeError(
                    "At least one job failed to run. Inspect the logs in the jobs folder."
                )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    prepare_parser = sub.add_parser(
        "prepare", help="Fetch and verify pinned task inputs without solutions"
    )
    prepare_parser.add_argument("--tasks", type=Path, required=True)
    run_parser = sub.add_parser(
        "run", help="Resume a local metered batch (uses Oxen.ai credits)"
    )
    run_parser.add_argument("--tasks", type=Path, required=True)
    run_parser.add_argument(
        "--budget-usd",
        type=float,
        required=True,
        help="Total estimated spend for this batch including earlier calls",
    )
    run_parser.add_argument("--workers", type=int, choices=range(1, 9), default=2)
    run_parser.add_argument(
        "--clean-images",
        action="store_true",
        help="Remove newly pulled task images after use",
    )
    for command in [
        run_parser,
        sub.add_parser(
            "report", help="Refresh Oxen Bench from saved jobs without inference"
        ),
    ]:
        command.add_argument("--batch", required=True)
        command.add_argument(
            "--jobs",
            type=Path,
            default=os.environ.get("OXEN_BENCH_JOBS") or ROOT / "jobs",
        )
        command.add_argument("--attempts", type=int, choices=[1, 3], default=1)
    args = parser.parse_args()
    if args.action == "prepare":
        prepare(args.tasks)
        return
    if args.action == "run":
        execute(args)
    record = publish(args.jobs, args.batch, args.attempts)
    print(
        record["id"], record["summary"], len(record["batch"]["pending"]), "unfinished"
    )


if __name__ == "__main__":
    main()
