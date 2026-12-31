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
from functools import cache, lru_cache
from pathlib import Path
from urllib.parse import quote
from urllib.request import urlopen

import report
from live import LiveTrial
from report import trace_summary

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
    "db-wal-recovery",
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
DISK_FLOOR = 16 * 1024**3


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


def validate_batch(batch):
    if not re.fullmatch("[a-z0-9-]{1,32}", batch):
        raise ValueError(
            "Choose a batch ID of up to 32 lowercase letters, digits or hyphens"
        )


def job_name(batch, attempt, task):
    validate_batch(batch)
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
    recording = path.parent / "agent/trajectory.json"
    stamp = (
        path.stat().st_mtime_ns,
        recording.stat().st_mtime_ns if recording.is_file() else None,
    )
    return graded_trial(path, task, suite, stamp)


# Hundreds of recordings can exceed a gigabyte. Retain only the redacted
# summaries across refreshes, invalidating them if a file is replaced.
@lru_cache(maxsize=600)
def graded_trial(path, task, suite, stamp):
    trial = json.loads(path.read_text())
    agent = trial.get("agent_info") or {}
    metadata = (trial.get("agent_result") or {}).get("metadata") or {}
    if (
        not trial.get("finished_at")
        or agent.get("name") != "oxen-harness"
        or (agent.get("model_info") or {}).get("name") != MODEL
        or metadata.get("reasoning_effort") != "low"
        or not re.fullmatch(
            # Harbor 0.31 shortens only the directory prefix. The full
            # task identity below is still required, even on collisions.
            re.escape(task[:32].rstrip("_-")) + r"__[A-Za-z0-9_-]{1,24}",
            path.parent.name,
        )
        or trial.get("trial_name") != path.parent.name
    ):
        return False
    row = report.from_result("oxen", trial)
    if row.task != f"{suite}/{task}" or row.reward is None:
        return False
    if row.usd() is None:
        # Timeouts can still have a real verifier grade. Keep the grade
        # but never price an incomplete token breakdown as a free call.
        row = row._replace(prompt=None, cached=None, output=None)
    return (
        row,
        datetime.fromisoformat(trial["finished_at"]).timestamp(),
        trace_summary(trial, path.parent),
    )


def report_id(batch):
    return "harbor-" + hashlib.sha256(("suite:" + batch).encode()).hexdigest()[:20]


def publish(jobs, batch, attempts):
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
                row, finished, trace = data
                if row.trial in traces:
                    raise ValueError(f"Duplicate Harbor trial: {row.trial}")
                times.append(finished)
                traces[row.trial] = trace
                rows.append(list(row[1:]))
    if not times:
        raise ValueError(f"No matching jobs for {batch} in {jobs}")
    record = {
        "id": report_id(batch),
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


def pop_ready(queue, active_tasks, storage, jobs, workers):
    # Simultaneous launches can see the same free space before Docker
    # allocates any of their working sets.
    free = shutil.disk_usage(jobs).free
    available = free - DISK_FLOOR - sum(storage[t] for t in active_tasks)
    blocked = None
    for position, (attempt, task) in queue.items():
        # A worker owns its image through cleanup, even on a resumed batch.
        if task in active_tasks:
            continue
        if blocked is not None:
            first, first_pass = blocked
            if attempt != first_pass or position - first >= workers:
                break
        if storage[task] <= available:
            return queue.pop(position)
        # Bound overtaking by original positions. A sliding window over
        # the remaining list could let every small job jump the same one.
        if blocked is None:
            blocked = position, attempt
    if blocked is not None and not active_tasks:
        task = queue[blocked[0]][1]
        needed = DISK_FLOOR + storage[task]
        raise RuntimeError(
            f"{task} needs {needed / 1024**3:.1f} GiB including "
            f"the disk reserve, {free / 1024**3:.1f} GiB free at "
            f"{jobs}. Resume after making space."
        )
    return None


def run_one(args, attempt, task, port, token):
    name = job_name(args.batch, attempt, task)
    offline = catalog()[task] == "deep-swe"
    folder = (args.tasks / task).resolve()
    config = tomllib.loads((folder / "task.toml").read_text())
    image = config["environment"]["docker_image"]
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
    env.pop("OXEN_HARBOR_TIME_BUDGET_SECS", None)
    env.pop("OXEN_HARBOR_GIT_DEFAULTS", None)
    if args.sandbox_git_identity:
        env["OXEN_HARBOR_GIT_DEFAULTS"] = "1"
    timeout = int(config.get("agent", {}).get("timeout_sec", 0))
    if timeout > 0:
        env["OXEN_HARBOR_TIME_BUDGET_SECS"] = str(timeout)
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
        job = args.jobs / name
        if result.returncode or not (job / "result.json").is_file():
            print(
                f"Harbor exited {result.returncode} for {name}. See {log.name}",
                file=sys.stderr,
            )
            return False
        # Harbor can exit zero and write a job summary even if the sandbox
        # never started. Stop dispatch before consuming more attempt slots.
        trials = list(job.glob("*/result.json"))
        trial = json.loads(trials[0].read_text()) if len(trials) == 1 else {}
        if not trial.get("agent_execution") and not trial.get("verifier_result"):
            print(
                f"No agent execution or verifier result for {name}. See {log.name}",
                file=sys.stderr,
            )
            return False
    return True


def check_batch(jobs, batch, binary, attempts):
    # The version string can be identical across different coding profiles.
    with binary.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    config = {
        "binary_sha256": digest,
        "model": MODEL,
        "attempts": attempts,
        "sources": {s: rev for s, (_, rev) in SOURCES.items()},
        "tasks": sorted(eligible()),
    }
    path = jobs / (batch + ".config.json")
    has_ledger = (jobs / (batch + ".jsonl")).is_file()
    if path.exists():
        recorded = json.loads(path.read_text())
        # Existing batches predate process-local Git defaults. Keep them unchanged.
        use_identity = recorded.pop("sandbox_git_identity", False)
        if recorded != config or type(use_identity) is not bool:
            raise ValueError(
                "A different build or task plan is recorded for this batch. Use the original configuration to resume."
            )
    else:
        use_identity = not has_ledger
    if not has_ledger and any(d.is_dir() for d in jobs.glob(batch + "a[123]_*")):
        raise ValueError(
            "Missing budget ledger for existing jobs. Restore the original .jsonl before resuming."
        )
    if not path.exists():
        config["sandbox_git_identity"] = use_identity
        path.write_text(json.dumps(config, sort_keys=True) + "\n")
    return use_identity


def execute(args):
    import fcntl

    from meter import Ledger, serve

    validate_batch(args.batch)
    jobs = args.jobs
    if (
        not os.environ.get("OXEN_API_KEY")
        or not Path(os.environ.get("OXEN_HARBOR_BINARY", "")).is_file()
    ):
        raise ValueError(
            "Set OXEN_API_KEY and OXEN_HARBOR_BINARY as described in the benchmark README"
        )
    jobs.mkdir(parents=True, exist_ok=True)
    with (jobs / (args.batch + ".lock")).open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        args.sandbox_git_identity = check_batch(
            jobs, args.batch, Path(os.environ["OXEN_HARBOR_BINARY"]), args.attempts
        )
        queue = dict(enumerate(planned(jobs, args.batch, args.attempts)))
        storage = {}
        for _, task in queue.values():
            if task in storage:
                continue
            path = args.tasks / task / "task.toml"
            if not path.is_file():
                raise ValueError(f"Prepare the task directory first. Missing {task}")
            size = tomllib.loads(path.read_text())["environment"].get("storage_mb", 0)
            if type(size) is not int or size < 0:
                raise ValueError(f"Invalid environment.storage_mb in {path}")
            storage[task] = size * 1024**2
        ledger = Ledger(jobs / (args.batch + ".jsonl"), args.budget_usd)
        live = {}

        def run_trial(attempt, task, port, token):
            label = job_name(args.batch, attempt, task)
            trial = LiveTrial(
                jobs,
                report_id(args.batch),
                task,
                attempt,
                args.tasks / task,
                token=token,
            )
            live[label] = trial
            try:
                return run_one(args, attempt, task, port, token)
            finally:
                live.pop(label)
                trial.close()

        with (
            serve(ledger, model_concurrency=args.model_concurrency, live=live) as (
                port,
                token,
            ),
            futures.ThreadPoolExecutor(max_workers=args.workers) as pool,
        ):
            pending = {}
            failed = False
            while pending or queue:
                while (
                    queue
                    and len(pending) < args.workers
                    and not failed
                    and not ledger.dispatch_blocker()
                ):
                    job = pop_ready(
                        queue, pending.values(), storage, jobs, args.workers
                    )
                    if job is None:
                        break
                    attempt, task = job
                    work = pool.submit(run_trial, attempt, task, port, token)
                    pending[work] = task
                if not pending:
                    break
                done, _ = futures.wait(
                    pending, timeout=15, return_when=futures.FIRST_COMPLETED
                )
                for work in done:
                    del pending[work]
                    failed |= not work.result()
                if any(d.is_dir() for d in jobs.glob(args.batch + "a[123]_*")):
                    data = publish(jobs, args.batch, args.attempts)
                    if done:
                        print(
                            data["summary"],
                            ledger.summary(),
                            flush=True,
                        )
            reason = ledger.dispatch_blocker() if queue else ledger.stop_reason
            if reason:
                raise RuntimeError(f"{reason} Existing jobs and grades were retained.")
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
    run_parser.add_argument(
        "--workers",
        type=int,
        choices=range(1, 9),
        default=2,
        help="Number of concurrent task environments (default 2)",
    )
    run_parser.add_argument(
        "--model-concurrency",
        type=int,
        choices=range(1, 9),
        default=3,
        help="Maximum simultaneous Oxen.ai requests across all workers (default 3)",
    )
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
    ledger = args.jobs / (args.batch + ".jsonl")
    if ledger.is_file():
        from meter import Budget

        print(Budget.load(ledger).summary())
    print(
        record["id"], record["summary"], len(record["batch"]["pending"]), "unfinished"
    )


if __name__ == "__main__":
    main()
