"""Loopback-only Oxen benchmark meter. Persist charges, never requests or credentials."""

import json
import math
import os
import secrets
import threading
from collections import Counter
from contextlib import contextmanager
from dataclasses import dataclass
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from time import monotonic, sleep

import httpx

MODEL = "deepseek-v4-1-flash"
ENDPOINT = "https://hub.oxen.ai/api/ai/chat/completions"
MAX_BYTES = 5_000_000
# One request at the configured 1M context / 262k output caps costs under $1
# even with zero cache hits at the December 2026 reference Oxen.ai rates.
RESERVE = 1.0
# One full client retry window. Pause the queue without cutting off a
# different trial that already has a working environment and can recover.
GATEWAY_WINDOW = 4
GATEWAY_ERRORS = (502, 503, 504)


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


@dataclass
class Budget:
    total: float = 0
    unpriced: float = 0
    unsettled: float = 0

    @classmethod
    def load(cls, path: Path):
        # Legacy rows are direct charges. A settlement is a delta only if
        # this job previously reserved a request, even with concurrent jobs.
        pending = Counter()
        charges = []
        unpriced = 0
        with path.open() as stream:
            for line in stream:
                row = json.loads(line)
                job, amount = row["job"], row["charge"]
                charges.append(amount)
                if row["status"] == "reserved":
                    pending[job] += 1
                    continue
                if pending[job]:
                    amount += RESERVE
                    pending[job] -= 1
                if amount == RESERVE:
                    unpriced += amount
        return cls(math.fsum(charges), unpriced, sum(pending.values()) * RESERVE)

    def summary(self):
        usage = self.total - self.unpriced - self.unsettled
        return (
            f"Estimated usage ${usage:.3f} · unpriced ${self.unpriced:.3f} · "
            f"unsettled ${self.unsettled:.3f} · cap total ${self.total:.3f}"
        )


def retry_seconds(status, headers):
    delay = headers.get("retry-after", "")
    if (
        status in (429, 502, 503, 504, 529)
        and len(delay) <= 9
        and delay.isascii()
        and delay.isdecimal()
    ):
        return int(delay)
    return None


class Cooldown:
    """One provider and credential per meter. Never park a paid slot waiting."""

    def __init__(self):
        self.lock = threading.Lock()
        self.until = 0
        self.gateways = 0

    def remaining(self):
        with self.lock:
            return max(0, math.ceil(self.until - monotonic()))

    def observe(self, status, delay):
        with self.lock:
            if status == 200:
                self.gateways = 0
            elif status in GATEWAY_ERRORS:
                # Share the client's short backoff when a gateway gives no hint.
                self.gateways = min(self.gateways + 1, GATEWAY_WINDOW)
                if delay is None:
                    delay = 2 ** (self.gateways - 1)
            if delay is not None:
                now = monotonic()
                self.until = max(self.until, now + delay)
                return math.ceil(self.until - now)
            return None


class Ledger:
    def __init__(self, path: Path, limit: float):
        if not math.isfinite(limit) or limit < RESERVE:
            raise ValueError("Budget must be at least $1")
        self.path = path
        self.limit = limit
        self.lock = threading.Lock()
        self.budget = Budget.load(path) if path.exists() else Budget()
        self.stop_reason = None
        self.gateway_failures = 0

    def dispatch_blocker(self):
        """Recheck before each container launch, including on resume."""
        with self.lock:
            if self.stop_reason:
                return self.stop_reason
            if self.spent + RESERVE > self.limit:
                return "Stopped at the spending limit."
            if self.gateway_failures >= GATEWAY_WINDOW:
                return (
                    f"Paused after {self.gateway_failures} consecutive gateway failures. "
                    "Check connectivity and provider health before resuming."
                )
            return None

    @property
    def spent(self):
        return self.budget.total

    def summary(self):
        with self.lock:
            return self.budget.summary()

    def _record(self, label, code, amount, *, transport_error=False, timing=None):
        row = {"job": label, "status": code, "charge": amount}
        if timing is not None:
            queued, forwarded = timing
            row["queue_ms"] = round((forwarded - queued) * 1000)
            row["forward_ms"] = round((monotonic() - forwarded) * 1000)
        # A local connection failure is also presented to the client as a 502.
        # Exception text can include private URLs. Persist only the distinction.
        if code in GATEWAY_ERRORS:
            row["origin"] = "transport" if transport_error else "upstream"
        with self.path.open("a") as f:
            print(json.dumps(row), file=f)
        self.budget.total += amount

    def reserve(self, label):
        with self.lock:
            if self.stop_reason:
                return False
            if self.spent + RESERVE > self.limit:
                self.stop_reason = "Stopped at the spending limit."
                return False
            self._record(label, "reserved", RESERVE)
            self.budget.unsettled += RESERVE
            return True

    def finish(
        self, label, status, amount, delay=None, *, transport_error=False, timing=None
    ):
        with self.lock:
            self._record(
                label,
                status,
                amount - RESERVE,
                transport_error=transport_error,
                timing=timing,
            )
            self.budget.unsettled -= RESERVE
            if status in GATEWAY_ERRORS:
                self.gateway_failures += 1
            else:
                self.gateway_failures = 0
            if amount == RESERVE:
                self.budget.unpriced += amount
            # The client refuses longer delays. Do not start a whole queue
            # of trials that would immediately exhaust the same retry policy.
            if delay is not None and delay > 120:
                self.stop_reason = (
                    f"Provider requested a {delay}s cooldown. Wait before resuming."
                )
            if status in {401, 402, 403}:
                self.stop_reason = f"Oxen.ai rejected a request (HTTP {status}). Check credentials and credits."


@contextmanager
def serve(
    ledger: Ledger, *, model_concurrency: int = 3, queue_timeout: float = 15, live=None
):
    if model_concurrency < 1:
        raise ValueError("At least one model request must be allowed")
    slots = threading.BoundedSemaphore(model_concurrency)
    cooldown = Cooldown()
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
            # The caller can retry as soon as it sees a rejection. Settle
            # the previous reservation before making that retry possible.
            error, delay = self.admit(label, data)
            if error is not None:
                if delay is None:
                    self.send_error(error)
                else:
                    self.send_response(error)
                    self.send_header("Retry-After", str(delay))
                    self.send_header("Content-Length", "0")
                    self.end_headers()

        def admit(self, label, data):
            # A different worker's backoff should not consume this client's
            # retries. Share one deadline for both waits, with no slot or
            # reservation held during a cooldown.
            queued = monotonic()
            deadline = queued + queue_timeout
            while slots.acquire(timeout=max(0, deadline - monotonic())):
                try:
                    remaining = cooldown.remaining()
                    if not remaining:
                        return self.forward(label, data, queued)
                finally:
                    slots.release()
                if remaining >= deadline - monotonic():
                    return 429, remaining
                sleep(remaining)
                if monotonic() >= deadline:
                    return 429, cooldown.remaining() or None
            return 429, None

        def forward(self, label, data, queued) -> tuple[int | None, int | None]:
            forwarded = monotonic()
            if not ledger.reserve(label):
                return 402, None
            status = None
            usage = None
            delay = None
            sent = False
            trial = live.get(label) if live is not None else None
            try:
                if trial:
                    trial.begin(data)
                with client.stream(
                    "POST",
                    ENDPOINT,
                    headers={"Authorization": "Bearer " + key},
                    json=data,
                ) as response:
                    status = response.status_code
                    delay = cooldown.observe(
                        status, retry_seconds(status, response.headers)
                    )
                    if status != 200:
                        return status, delay
                    self.send_response(200)
                    self.send_header("Content-Type", "text/event-stream")
                    self.end_headers()
                    sent = True
                    for line in response.iter_lines():
                        if line.startswith("data:"):
                            try:
                                event = json.loads(line[5:])
                                if isinstance(event, dict):
                                    if event.get("usage"):
                                        usage = event["usage"]
                                    choices = event.get("choices")
                                    if (
                                        trial
                                        and isinstance(choices, list)
                                        and choices
                                        and isinstance(choices[0], dict)
                                    ):
                                        trial.delta(choices[0].get("delta"))
                            except ValueError:
                                pass
                        self.wfile.write((line + "\n").encode())
            except (OSError, httpx.HTTPError):
                if not sent:
                    delay = cooldown.observe(502, None)
                    return 502, delay
            finally:
                code = 502 if status is None else status
                ledger.finish(
                    label,
                    code,
                    charge(code, usage),
                    delay,
                    transport_error=status is None,
                    timing=(queued, forwarded),
                )
                if trial:
                    trial.end(code)
            return None, None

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
