#!/usr/bin/env python3
"""A mock model endpoint for trying lineups offline, with no API key or spend.

    scripts/mock-lineup-endpoint.py 18431 /tmp/lineup-requests.log

It speaks the OpenAI-style streaming API the harness uses and answers by the
request's model, so each stage of a lineup is visible:

  tiny     the plan check: PLAN for a prompt containing BIG, else DIRECT
  planner  writes .oxen-harness/plans/feature.md, then says it is ready
  coder    reads and rewrites a.rs for an approved plan or a fix prompt
  finder   a code-review report with one confirmed finding

GET /models lists the five models with made-up rates, so spend is priced.
Every request is appended to the log as "model<TAB>prompt<TAB>effort<TAB>tools".
See "Try it offline" in plans/lineups.md for the commands to run against it.
"""
import json, sys, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

LOG = sys.argv[2]
REPORT = json.dumps({"findings": [{"title": "broken() is undefined", "file": "a.rs", "line": 1,
    "priority": 1, "verdict": "CONFIRMED", "body": "No such function.",
    "failure_scenario": "any build fails"}],
    "overall_correctness": "incorrect", "overall_explanation": "One confirmed bug."})
RATES = {"planner": (10e-6, 50e-6), "coder": (0.2e-6, 0.8e-6), "finder": (3e-6, 12e-6),
         "tiny": (0.1e-6, 0.4e-6), "mock-model": (1e-6, 2e-6)}

def chunk(obj):
    return ("data: " + json.dumps(obj) + "\n\n").encode()

def text_reply(text):
    out = []
    for i in range(0, len(text), 7):
        out.append(chunk({"choices": [{"index": 0, "delta": {"content": text[i:i+7]}}]}))
    out.append(chunk({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}))
    return out

def tool_reply(name, args):
    return [chunk({"choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0,
        "id": "call_%d" % int(time.time() * 1000), "type": "function",
        "function": {"name": name, "arguments": json.dumps(args)}}]}}]}),
        chunk({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]})]

class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_GET(self):
        body = json.dumps({"data": [{"id": m, "name": m, "context_length": 200000,
            "max_output_tokens": 32000,
            "pricing": {"method": "token", "input_cost_per_token": i, "output_cost_per_token": o}}
            for m, (i, o) in RATES.items()]}).encode()
        self.send_response(200); self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body))); self.end_headers(); self.wfile.write(body)
    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers["content-length"])))
        model, msgs = req["model"], req["messages"]
        last_user = max((i for i, m in enumerate(msgs) if m["role"] == "user"), default=0)
        tools_run = sum(1 for m in msgs[last_user:] if m["role"] == "tool")
        ran_tool = tools_run > 0
        prompt = msgs[last_user].get("content")
        if isinstance(prompt, list):
            prompt = " ".join(p.get("text", "") for p in prompt)
        prompt = prompt or ""
        if model == "tiny":
            parts = text_reply("PLAN" if "BIG" in prompt else "DIRECT")
        elif model == "planner":
            parts = text_reply("The plan is ready in .oxen-harness/plans/feature.md.") if ran_tool else \
                tool_reply("write_file", {"path": ".oxen-harness/plans/feature.md",
                    "content": "## Approach\nMake a() call broken().\n"})
        elif model == "coder":
            edit = "broken" if "approved-plan" in prompt else "fixed" if "Fix every finding" in prompt else None
            if edit and tools_run == 0:
                parts = tool_reply("read_file", {"path": "a.rs"})
            elif edit and tools_run == 1:
                parts = tool_reply("write_file", {"path": "a.rs", "content": "fn a() { %s() }\n" % edit})
            elif ran_tool:
                parts = text_reply("Done. I checked the file.")
            else:
                parts = text_reply("Here is a small answer with **markdown**.")
        elif model == "finder":
            parts = text_reply(REPORT)
        else:
            parts = text_reply("Hello from " + model + ".")
        with open(LOG, "a") as f:
            f.write("%s\t%s\teffort=%s\ttools=%s\n" % (model, prompt[:60].replace("\n", " "),
                req.get("reasoning_effort"), "yes" if ran_tool else "no"))
        self.send_response(200); self.send_header("content-type", "text/event-stream"); self.end_headers()
        for p in parts:
            self.wfile.write(p); self.wfile.flush(); time.sleep(0.002)
        self.wfile.write(chunk({"choices": [], "usage": {"prompt_tokens": 2000,
            "completion_tokens": 200, "total_tokens": 2200}}))
        self.wfile.write(b"data: [DONE]\n\n"); self.wfile.flush()

ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
