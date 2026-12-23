"""Run a fresh Oxen pilot batch in Harbor and update Oxen Bench after grading."""

import argparse
import os
import subprocess
from pathlib import Path
from uuid import uuid4

import report


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "tasks", type=Path, nargs="+", help="Directories containing task.toml"
    )
    parser.add_argument(
        "--attempts", type=int, default=1, help="Samples per task (default 1)"
    )
    args = parser.parse_args(argv)
    if args.attempts < 1:
        parser.error("--attempts must be positive")
    for task in args.tasks:
        if not (task / "task.toml").is_file():
            parser.error(f"Expected a task directory at {task}")

    env = os.environ.copy()
    env["PYTHONPATH"] = os.pathsep.join(
        filter(None, [str(report.ROOT), env.get("PYTHONPATH")])
    )
    env["OXEN_HARBOR_REASONING_EFFORT"] = "low"
    root = Path(env.get("OXEN_BENCH_JOBS") or report.ROOT / "jobs")
    jobs = []
    for task in args.tasks:
        # A shared jobs folder may also contain diagnostics and concurrent runs.
        name = "oxen-" + uuid4().hex
        command = [
            "harbor",
            "run",
            "-a",
            "oxen:Oxen",
            "-m",
            "deepseek-v4-1-flash",
            "-p",
            str(task.resolve()),
            "-k",
            str(args.attempts),
            "-n",
            "1",
            "--no-force-build",
            "--max-retries",
            "0",
            "--jobs-dir",
            str(root),
            "--job-name",
            name,
        ]
        subprocess.run(command, check=True, env=env)
        jobs.append(str(root / name))
    report.main(jobs)


if __name__ == "__main__":
    main()
