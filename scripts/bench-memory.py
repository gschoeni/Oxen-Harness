#!/usr/bin/env python3
"""Offline memory regression benchmark. Uses fresh CLI processes and a local SSE sink.

Usage: scripts/bench-memory.py [path/to/oxen-harness] [--projects 10]
Only synthetic data. The sink scores the actual wire context, not generated prose.
"""
import argparse
from collections import Counter
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import sqlite3
import statistics
import subprocess
import tempfile
import threading
import time


# Keep out-of-vocabulary cases here. This is a diagnostic, not a leaderboard.
CASES = [
    ("Compiler", "Which toolchain builds this?"),
    ("Nextest", "Run the tests"),
    ("Login", "Please investigate authentication"),
    ("Deployment", "How do I ship a release?"),
    ("Postgres", "Which database is in use?"),
    ("Prettier", "How do we format javascript?"),
    ("README", "Where are the docs?"),
    ("Telemetry", "Where are the metrics collected?"),
    ("Caching", "Why is the second request faster?"),
    ("Migrations", "How is the schema upgraded?"),
]


class Sink(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.prompts.append(body["messages"][-1]["content"])
        chunk = {"choices": [{"index": 0, "delta": {"content": "ok"}, "finish_reason": "stop"}]}
        data = ("data: " + json.dumps(chunk) + "\n\ndata: [DONE]\n\n").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def run(binary, projects, home, server):
    env = dict(HOME=str(home), PATH=os.environ["PATH"], NO_COLOR="1",
               OXEN_HARNESS_DIR=str(home / "state"), CODEX_HOME=str(home / "codex"),
               CLAUDE_CONFIG_DIR=str(home / "claude"), OXEN_API_KEY="local-fixture")
    flags = ["--base-url", f"http://127.0.0.1:{server.server_port}/api/ai", "--model", "primary"]
    counts = Counter()
    elapsed, tokens = [], []

    def chat(root, question):
        start = time.monotonic()
        n = len(server.prompts)
        subprocess.run([binary, *flags, "-p", question], cwd=root, env=env, timeout=20,
                       stdout=subprocess.DEVNULL, check=True)
        elapsed.append((time.monotonic() - start) * 1000)
        assert len(server.prompts) == n + 1, "Unexpected extra model request"
        wire = server.prompts[-1]
        assert wire.endswith(question)
        memory = wire[:-len(question)]
        assert len(memory.encode()) <= 6000
        tokens.append((len(memory) + 3) // 4)
        return memory

    chat(home, "Initialize the isolated database")
    for i in range(projects):
        root = home / f"repo{i}"
        root.mkdir()
        # Identical imported fixtures across builds, independent of onboarding UI.
        with sqlite3.connect(home / "state" / "history.sqlite") as db:
            for j, (title, _) in enumerate(CASES):
                db.execute("INSERT INTO project_memories VALUES(?,?,?,?,?,?,?)",
                           (str(root), f"id{i}-{j}", "seen", "v1", "Claude", title,
                            f"Reference number MARK{i}X{j}Z"))
        for j, (title, question) in enumerate(CASES):
            marker = f"MARK{i}X{j}Z"
            for kind, prompt in [("literal", f"Explain {title}"), ("paraphrase", question)]:
                memory = chat(root, prompt)
                counts[kind] += int(marker in memory)
                counts["extra_excerpts"] += memory.count("Project memory (") - int(marker in memory)
        counts["unrelated_recall"] += bool(chat(root, "Find a button with low contrast"))
        counts["echo_on_save"] += bool(chat(root, "Remember that the package manager is npm."))
        counts["remembered"] += "manager is npm" in chat(root, "Which package manager?")
        chat(root, "Actually, use pnpm instead of npm.")
        updated = chat(root, "Which package manager?")
        counts["corrected"] += "pnpm" in updated
        counts["stale"] += "manager is npm" in updated
        counts["followup_correction"] += "pnpm" in chat(root, "How do I install dependencies?")
        counts["cross_project"] += bool(chat(home, "Which package manager and compiler?"))
    return dict(counts, projects=projects, sessions=len(elapsed), calls=len(server.prompts),
                literal_total=len(CASES)*projects, paraphrase_total=len(CASES)*projects,
                max_estimated_memory_tokens=max(tokens), mean_estimated_memory_tokens=round(statistics.mean(tokens), 1),
                median_process_ms=round(statistics.median(elapsed), 1), hosted_cost_usd=0)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", nargs="?", type=Path, default=Path("target/debug/oxen-harness"))
    parser.add_argument("--projects", type=int, default=10)
    parser.add_argument("--check", action="store_true", help="Fail on a regression from the recorded results")
    args = parser.parse_args()
    if args.projects < 1:
        parser.error("--projects must be positive")
    with tempfile.TemporaryDirectory() as tmp, HTTPServer(("127.0.0.1", 0), Sink) as server:
        server.prompts = []
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            result = run(args.binary.resolve(), args.projects, Path(tmp).resolve(), server)
            print(json.dumps(result, indent=2))
            if args.check:
                failures = [k for k in ("extra_excerpts", "unrelated_recall", "echo_on_save", "stale",
                                        "cross_project") if result[k]]
                targets = dict(literal=len(CASES), paraphrase=7, remembered=1, corrected=1, followup_correction=1)
                failures += [k for k, n in targets.items() if result[k] < n * args.projects]
                if failures:
                    raise SystemExit("Memory regression in " + ", ".join(failures))
        finally:
            server.shutdown()
