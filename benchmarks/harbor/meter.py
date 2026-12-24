"""Loopback-only Oxen benchmark meter. Persist charges, never requests or credentials."""

import json
import math
import os
import secrets
import threading
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import httpx

MODEL = "deepseek-v4-1-flash"
ENDPOINT = "https://hub.oxen.ai/api/ai/chat/completions"
MAX_BYTES = 5_000_000
# One request at the configured 1M context / 262k output caps costs under $1
# even with zero cache hits at the December 2026 reference Oxen.ai rates.
RESERVE = 1.0


def valid_request(body):
    return (
        isinstance(body, dict)
        and body.get("model") == MODEL
        and body.get("stream") is True
        and body.get("reasoning_effort") == "low"
        and type(body.get("max_tokens")) is int
        and 0 < body["max_tokens"] <= 262144
    )


def estimate(usage):
    if not isinstance(usage, dict):
        return RESERVE
    prompt = usage.get("prompt_tokens")
    output = usage.get("completion_tokens")
    details = usage.get("prompt_tokens_details") or {}
    if not isinstance(details, dict):
        return RESERVE
    cached = details.get("cached_tokens", usage.get("prompt_cache_hit_tokens", 0))
    if (
        not all(type(t) is int and t >= 0 for t in (prompt, output, cached))
        or not prompt
        or cached > prompt
    ):
        return RESERVE
    return ((prompt - cached) * 0.39 + cached * 0.0091 + output * 1.56) / 1e6


def charge(status, usage):
    # The provider rejects overloaded requests before running the model.
    if 400 <= status < 500 or status == 529:
        return 0
    return estimate(usage)


class Ledger:
    def __init__(self, path: Path, limit: float):
        if not math.isfinite(limit) or limit < RESERVE:
            raise ValueError("Budget must be at least $1")
        self.path = path
        self.limit = limit
        self.lock = threading.Lock()
        self.spent = (
            math.fsum(
                json.loads(line)["charge"] for line in path.read_text().splitlines()
            )
            if path.exists()
            else 0
        )
        self.stop_reason = None

    def _record(self, label, code, amount):
        with self.path.open("a") as f:
            print(json.dumps({"job": label, "status": code, "charge": amount}), file=f)
        self.spent += amount

    def reserve(self, label):
        with self.lock:
            if self.stop_reason:
                return False
            if self.spent + RESERVE > self.limit:
                self.stop_reason = "Stopped at the spending limit."
                return False
            self._record(label, "reserved", RESERVE)
            return True

    def finish(self, label, status, amount):
        with self.lock:
            self._record(label, status, amount - RESERVE)
            if status in {401, 402, 403}:
                self.stop_reason = f"Oxen.ai rejected a request (HTTP {status}). Check credentials and credits."


@contextmanager
def serve(ledger: Ledger, *, model_concurrency: int = 3, queue_timeout: float = 15):
    if model_concurrency < 1:
        raise ValueError("At least one model request must be allowed")
    slots = threading.BoundedSemaphore(model_concurrency)
    token = secrets.token_hex(32)
    key = os.environ["OXEN_API_KEY"]

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            # BaseHTTPRequestHandler otherwise logs URLs supplied by the guest.
            pass

        def do_POST(self):
            parts = self.path.split("/")
            if (
                not secrets.compare_digest(
                    self.headers.get("Authorization", ""), "Bearer " + token
                )
                or len(parts) != 5
                or parts[2:] != ["v1", "chat", "completions"]
            ):
                self.send_error(403)
                return
            label = parts[1]
            try:
                length = int(self.headers.get("Content-Length", "0"))
                if not 0 < length <= MAX_BYTES:
                    raise ValueError
                data = json.loads(self.rfile.read(length))
                if not valid_request(data):
                    raise ValueError
            except ValueError:
                self.send_error(400)
                return
            # Hold a slot through the final stream event. Waiting for one
            # must never create a charge or exhaust the shared budget.
            if not slots.acquire(timeout=queue_timeout):
                self.send_error(429)
                return
            try:
                error = self.forward(label, data)
            finally:
                slots.release()
            # The caller can retry as soon as it sees a rejection. Settle
            # the previous reservation before making that retry possible.
            if error is not None:
                self.send_error(error)

        def forward(self, label, data) -> int | None:
            if not ledger.reserve(label):
                return 402
            status = 502
            usage = None
            sent = False
            try:
                with client.stream(
                    "POST",
                    ENDPOINT,
                    headers={"Authorization": "Bearer " + key},
                    json=data,
                ) as response:
                    status = response.status_code
                    if status != 200:
                        return status
                    self.send_response(200)
                    self.send_header("Content-Type", "text/event-stream")
                    self.end_headers()
                    sent = True
                    for line in response.iter_lines():
                        if line.startswith("data:"):
                            try:
                                event = json.loads(line[5:])
                                if isinstance(event, dict) and event.get("usage"):
                                    usage = event["usage"]
                            except ValueError:
                                pass
                        self.wfile.write((line + "\n").encode())
            except (OSError, httpx.HTTPError):
                if not sent:
                    return 502
            finally:
                ledger.finish(label, status, charge(status, usage))
            return None

    with (
        httpx.Client(timeout=185) as client,
        ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server,
    ):
        thread = threading.Thread(
            target=server.serve_forever, args=(0.05,), daemon=True
        )
        thread.start()
        try:
            yield server.server_port, token
        finally:
            server.shutdown()
            thread.join()
