#!/usr/bin/env python3
"""Deterministic CLI regression tests. No credentials, downloads or generated code."""
import argparse
import json
import os
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path


def call(name, **args):
    return {"type": "function", "function": {"name": name, "arguments": json.dumps(args)}}


def replay(binary, program, flags=(), seed=None):
    requests = []

    class Model(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            raw = self.rfile.read(int(self.headers["Content-Length"]))
            requests.append((json.loads(raw), len(raw)))
            step = program[len(requests) - 1] if len(requests) <= len(program) else "Unexpected"
            calls = isinstance(step, list)
            delta = {"content": step} if not calls else {"tool_calls": [
                dict(c, index=i, id=f"t{i}") for i, c in enumerate(step)
            ]}
            event = {"choices": [{"index": 0, "delta": delta,
                                  "finish_reason": "tool_calls" if calls else "stop"}]}
            data = f"data: {json.dumps(event)}\n\ndata: [DONE]\n\n".encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with tempfile.TemporaryDirectory() as home, HTTPServer(("127.0.0.1", 0), Model) as server:
        root = Path(home) / "project"
        root.mkdir()
        for name, body in (seed or {"VERSION": "1\n"}).items():
            (root / name).write_text(body)
        env = dict(PATH=os.environ["PATH"], HOME=home, OXEN_HARNESS_DIR=str(Path(home) / "state"),
                   NO_COLOR="1", OXEN_API_KEY="fixture-only")
        thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.01})
        thread.start()
        try:
            run = subprocess.run([binary, "--base-url", f"http://127.0.0.1:{server.server_port}/api/ai",
                                  "--model", "primary", "--coding", *flags, "-p", "Update VERSION"],
                                 env=env, cwd=root, text=True, capture_output=True,
                                 stdin=subprocess.DEVNULL, timeout=30)
        finally:
            server.shutdown()
            thread.join()
        assert len(requests) == len(program), (run.stderr, len(requests), len(program))
        return run, [r for r, _ in requests], sum(n for _, n in requests)


def verification(binary):
    read = [call("read_file", path="VERSION")]
    loop, _, _ = replay(binary, [read] * 6)
    assert loop.returncode != 0 and "tool loop" in loop.stderr, loop
    unknown, _, _ = replay(binary, [], ["--verify", "auto"])
    assert unknown.returncode != 0 and "could not detect" in unknown.stderr, unknown
    check = ["--verify", "grep -qx 2 VERSION", "--draft-model", "draft"]
    ok, calls, _ = replay(binary, ["Done"], check, {"VERSION": "2\n"})
    assert ok.returncode == 0 and calls[0]["model"] == "draft", ok
    assert "grep -qx" not in ok.stderr, ok.stderr
    fixed, calls, _ = replay(binary, ["Done", read, [
        call("edit_file", file_path="VERSION", old_string="1", new_string="2")
    ], "Fixed"], check)
    assert fixed.returncode == 0 and "verified" in fixed.stderr, fixed
    assert [r["model"] for r in calls] == ["draft", "primary", "primary", "primary"]
    failed, _, _ = replay(binary, ["Done", "Done"], check)
    assert failed.returncode != 0 and "failed" in failed.stderr, failed
    print("Passed loop stop, first-pass verification, repair escalation and failed recheck")


def workloads(binary):
    file = "records.txt"
    rows = {file: "".join(f"item_{i:04d}=standard_value_for_this_row\n" for i in range(600))}
    overlap = [[call("read_file", path=file, offset=n, limit=380)] for n in (1, 41)]
    _, calls, size = replay(binary, [*overlap, "Done"], seed=rows)
    latest = calls[-1]["messages"][-1]["content"]
    assert "item_0419" in latest
    data = {"overlap_request_bytes": size, "second_result_bytes": len(latest.encode())}
    code = "parser.py"
    functions = {code: "".join(f"def fn_{i}():\n    return {i}\n" for i in range(240))}
    wide = [call("read_file", path=code, offset=1, limit=480)]
    _, calls, total = replay(binary, [wide, "Done"], seed=functions)
    data["wide_result_bytes"] = len(calls[-1]["messages"][-1]["content"].encode())
    data["wide_request_bytes"] = total
    if any("symbol" in t["function"]["parameters"]["properties"]
           for t in calls[0]["tools"] if t["function"]["name"] == "read_file"):
        _, calls, size = replay(binary, [[call("read_file", path=code, symbol="fn_142")], "Done"], seed=functions)
        narrow = calls[-1]["messages"][-1]["content"]
        assert "return 142" in narrow and "return 143" not in narrow
        assert len(narrow.encode()) * 10 < data["wide_result_bytes"]
        data.update(symbol_result_bytes=len(narrow.encode()), symbol_request_bytes=size)
    return data


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", default="target/debug/oxen-harness", type=Path)
    parser.add_argument("--baseline", type=Path)
    args = parser.parse_args()
    verification(args.binary.resolve())
    current = workloads(args.binary.resolve())
    print("Current", current)
    assert current["second_result_bytes"] < 2500
    if args.baseline:
        old = workloads(args.baseline.resolve())
        print("Baseline", old)
        assert current["overlap_request_bytes"] < old["overlap_request_bytes"]
