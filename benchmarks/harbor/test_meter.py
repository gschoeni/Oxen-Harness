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
