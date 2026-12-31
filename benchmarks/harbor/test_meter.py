import json
import threading
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import httpx

from meter import MODEL, Ledger, estimate, serve, valid_request


class MeterTests(unittest.TestCase):
    def test_estimate_accounts_for_cache_and_keeps_reservation_when_usage_is_missing(
        self,
    ):
        self.assertAlmostEqual(
            estimate(
                {
                    "prompt_tokens": 1000,
                    "completion_tokens": 200,
                    "prompt_tokens_details": {"cached_tokens": 900},
                }
            ),
            (100 * 0.39 + 900 * 0.0091 + 200 * 1.56) / 1e6,
        )
        self.assertEqual(estimate(None), 1)
        self.assertEqual(
            estimate(
                {
                    "prompt_tokens": 9,
                    "completion_tokens": 20,
                    "prompt_cache_hit_tokens": 25,
                }
            ),
            1,
        )

    def test_reserve_before_forwarding_and_resume_counts_interrupted_requests(self):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "meter.jsonl"
            ledger = Ledger(path, 2)
            self.assertTrue(ledger.reserve("a"))
            self.assertTrue(ledger.reserve("b"))
            self.assertFalse(ledger.reserve("c"))
            ledger.finish("a", 200, 0.08)
            self.assertAlmostEqual(ledger.spent, 1.08)
            self.assertAlmostEqual(Ledger(path, 2).spent, 1.08)
            self.assertFalse(Ledger(path, 2).reserve("d"))

    def test_only_expected_streamed_requests_are_forwarded(self):
        body = {
            "model": "deepseek-v4-1-flash",
            "stream": True,
            "max_tokens": 262144,
            "reasoning_effort": "low",
        }
        self.assertTrue(valid_request(body))
        for field, value in [
            ("model", "other"),
            ("stream", False),
            ("max_tokens", 262145),
            ("reasoning_effort", "high"),
        ]:
            self.assertFalse(valid_request({**body, field: value}))

    def test_explicit_overload_is_free_but_unknown_transport_cost_is_reserved(self):
        from meter import charge

        self.assertEqual(charge(529, None), 0)
        self.assertEqual(charge(429, None), 0)
        self.assertEqual(charge(502, None), 1)
        self.assertEqual(charge(200, None), 1)

    def test_rejected_credential_blocks_future_requests_and_new_jobs(self):
        for code in [401, 402, 403]:
            with TemporaryDirectory() as tmp:
                ledger = Ledger(Path(tmp) / "meter.jsonl", 8)
                self.assertTrue(ledger.reserve("a"))
                ledger.finish("a", code, 0)
                self.assertIn(str(code), ledger.stop_reason)
                self.assertFalse(ledger.reserve("b"))
                self.assertEqual(ledger.spent, 0)

    def test_failed_gateway_window_pauses_dispatch_but_allows_active_recovery(self):
        with TemporaryDirectory() as tmp:
            ledger = Ledger(Path(tmp) / "ledger", 20)
            for status in [502, 503, 504, 200, 503, 502, 504, 502]:
                self.assertIsNone(ledger.dispatch_blocker())
                self.assertTrue(ledger.reserve("active"))
                ledger.finish("active", status, 0.1 if status == 200 else 1)
            self.assertIn("gateway", ledger.dispatch_blocker())
            self.assertTrue(ledger.reserve("active"))
            ledger.finish("active", 200, 0.2)
            self.assertIsNone(ledger.dispatch_blocker())
            self.assertAlmostEqual(ledger.spent, 7.3)

    def test_parallel_streams_share_a_limit_before_reserving_money(self):
        ready = threading.Barrier(3, timeout=5)
        release = threading.Event()

        def respond(request):
            if not release.is_set():
                ready.wait()
                if not release.wait(timeout=5):
                    raise AssertionError("streams did not finish")
            return httpx.Response(529)

        with (
            TemporaryDirectory() as tmp,
            httpx.Client(trust_env=False, timeout=5) as guest,
            patch.dict("os.environ", {"OXEN_API_KEY": "fake"}),
            patch(
                "meter.httpx.Client",
                return_value=httpx.Client(transport=httpx.MockTransport(respond)),
            ),
        ):
            ledger = Ledger(Path(tmp) / "ledger.jsonl", 3)
            with (
                serve(ledger, model_concurrency=2, queue_timeout=0) as (port, token),
                ThreadPoolExecutor(max_workers=2) as pool,
            ):

                def request():
                    return guest.post(
                        f"http://127.0.0.1:{port}/job/v1/chat/completions",
                        json={
                            "model": MODEL,
                            "stream": True,
                            "reasoning_effort": "low",
                            "max_tokens": 10,
                        },
                        headers={"Authorization": "Bearer " + token},
                    ).status_code

                first = [pool.submit(request) for _ in range(2)]
                try:
                    ready.wait()
                    self.assertEqual(request(), 429)
                    self.assertEqual(ledger.spent, 2)
                    self.assertEqual(len(ledger.path.read_text().splitlines()), 2)
                finally:
                    release.set()
                self.assertEqual([job.result() for job in first], [529, 529])
                self.assertEqual(request(), 529)
                self.assertEqual(ledger.spent, 0)

    def test_budget_separates_estimates_unpriced_and_unsettled_after_restart(self):
        from meter import Budget

        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "meter.jsonl"
            path.write_text('{"job":"legacy","status":200,"charge":0.03}\n')
            ledger = Ledger(path, 10)
            self.assertTrue(ledger.reserve("outstanding"))
            for status, amount in [(503, 1), (200, 1), (200, 0.09), (429, 0)]:
                self.assertTrue(ledger.reserve("done"))
                ledger.finish("done", status, amount)
            summary = Budget.load(path).summary()
            self.assertEqual(ledger.summary(), summary)
            self.assertIn("usage $0.120", summary)
            self.assertIn("unpriced $2.000", summary)
            self.assertIn("unsettled $1.000", summary)
            self.assertIn("total $3.120", summary)
            self.assertAlmostEqual(Ledger(path, 10).spent, 3.12)

    def test_workers_share_retry_delays_without_another_request_or_reservation(self):
        from meter import retry_seconds

        for value in ["+1", "12, 3", "private", "0.5", "1234567890"]:
            self.assertIsNone(retry_seconds(503, httpx.Headers({"retry-after": value})))
        self.assertIsNone(retry_seconds(400, httpx.Headers({"retry-after": "3"})))
        replies = iter(
            [
                httpx.Response(
                    503, headers={"Retry-After": "17", "x-private": "secret"}
                ),
                httpx.Response(429),
            ]
        )

        def respond(request):
            reply = next(replies, None)
            if reply is None:
                raise httpx.ConnectError("private network detail", request=request)
            return reply

        now = 100
        with (
            TemporaryDirectory() as tmp,
            httpx.Client(trust_env=False, timeout=5) as guest,
            patch.dict("os.environ", {"OXEN_API_KEY": "fake"}),
            patch(
                "meter.httpx.Client",
                return_value=httpx.Client(transport=httpx.MockTransport(respond)),
            ),
            patch("meter.monotonic", side_effect=lambda: now),
        ):
            ledger = Ledger(Path(tmp) / "ledger.jsonl", 3)
            with serve(ledger) as (port, token):

                def request(job):
                    return guest.post(
                        f"http://127.0.0.1:{port}/{job}/v1/chat/completions",
                        json={
                            "model": MODEL,
                            "stream": True,
                            "reasoning_effort": "low",
                            "max_tokens": 10,
                        },
                        headers={"Authorization": "Bearer " + token},
                    )

                first = request("a")
                self.assertEqual(first.status_code, 503)
                self.assertEqual(first.headers["retry-after"], "17")
                self.assertNotIn("x-private", first.headers)
                now += 2.5
                second = request("b")
                self.assertEqual(second.status_code, 429)
                self.assertEqual(second.headers["retry-after"], "15")
                self.assertEqual(len(ledger.path.read_text().splitlines()), 2)
                now += 14.5
                self.assertEqual(request("c").status_code, 429)
                self.assertEqual(len(ledger.path.read_text().splitlines()), 4)
                self.assertEqual(ledger.spent, 1)
                self.assertEqual(request("d").status_code, 502)
                log = ledger.path.read_text()
                self.assertNotIn("private", log)
                rows = list(map(json.loads, log.splitlines()))
                self.assertEqual(rows[1]["origin"], "upstream")
                self.assertEqual(rows[-1]["origin"], "transport")
                self.assertEqual(ledger.spent, 2)

    def test_short_shared_backoff_does_not_spend_another_clients_retry(self):
        now = 100
        calls = []

        def respond(request):
            nonlocal now
            calls.append(now)
            if len(calls) == 1:
                raise httpx.ConnectError("offline", request=request)
            now += 0.25
            return httpx.Response(529)

        def advance(seconds):
            nonlocal now
            self.assertEqual(ledger.spent, 1)
            now += seconds

        with (
            TemporaryDirectory() as tmp,
            httpx.Client(trust_env=False, timeout=5) as guest,
            patch.dict("os.environ", {"OXEN_API_KEY": "fake"}),
            patch(
                "meter.httpx.Client",
                return_value=httpx.Client(transport=httpx.MockTransport(respond)),
            ),
            patch("meter.monotonic", side_effect=lambda: now),
            patch("meter.sleep", side_effect=advance, create=True),
        ):
            ledger = Ledger(Path(tmp) / "ledger", 3)
            with serve(ledger, model_concurrency=1) as (port, token):
                for job, status in [("writer", 502), ("reader", 529)]:
                    response = guest.post(
                        f"http://127.0.0.1:{port}/{job}/v1/chat/completions",
                        json={
                            "model": MODEL,
                            "stream": True,
                            "reasoning_effort": "low",
                            "max_tokens": 10,
                        },
                        headers={"Authorization": "Bearer " + token},
                    )
                    self.assertEqual(response.status_code, status)
            self.assertEqual(calls, [100, 101])
            rows = list(map(json.loads, ledger.path.read_text().splitlines()))
            self.assertEqual(len(rows), 4)
            self.assertEqual(rows[-1]["queue_ms"], 1000)
            self.assertEqual(rows[-1]["forward_ms"], 250)
            self.assertEqual(ledger.spent, 1)

    def test_long_provider_delays_stop_new_jobs_instead_of_burning_the_queue(self):
        with TemporaryDirectory() as tmp:
            ledger = Ledger(Path(tmp) / "ledger.jsonl", 5)
            ledger.reserve("a")
            ledger.finish("a", 429, 0, delay=121)
            self.assertIn("121", ledger.stop_reason)
            self.assertFalse(ledger.reserve("b"))
            self.assertEqual(ledger.spent, 0)

    def test_overlap_never_shortens_a_cooldown_and_a_success_resets_the_fallback(self):
        from meter import Cooldown

        with patch("meter.monotonic", return_value=100):
            gate = Cooldown()
            self.assertEqual(gate.observe(502, None), 1)
            self.assertEqual(gate.observe(504, None), 2)
            self.assertEqual(gate.observe(503, 33), 33)
            self.assertEqual(gate.observe(429, 1), 33)
            gate.observe(200, None)
            self.assertEqual(gate.remaining(), 33)
        with patch("meter.monotonic", return_value=134):
            self.assertEqual(gate.remaining(), 0)
            self.assertEqual(gate.observe(502, None), 1)
