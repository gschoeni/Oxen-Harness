import json
import os
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import httpx

from live import LiveTrial
from meter import MODEL, Ledger, serve


class LiveTests(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory()))
        (self.root / "instruction.md").write_text("Summarize a recipe.")
        self.trial = LiveTrial(
            self.root, "harbor-1234567890abcdef1234", "pie.v2", 2, self.root
        )
        self.addCleanup(self.trial.close)

    def events(self):
        return [json.loads(line) for line in self.trial.path.read_text().splitlines()]

    def test_streams_public_content_and_parallel_calls_without_private_fields(self):
        self.assertEqual(self.trial.path.stat().st_mode & 0o777, 0o600)
        self.trial.begin({"messages": [{"role": "system", "content": "private"}]})
        self.trial.delta({"content": "Hello ", "reasoning_content": "private"})
        self.assertEqual(self.events()[-1], {"type": "text", "text": "Hello "})
        self.trial.delta(
            {
                "content": "🌽",
                "tool_calls": [
                    {
                        "index": 1,
                        "id": "b",
                        "function": {"name": "search", "arguments": "{"},
                    },
                    {
                        "index": 0,
                        "id": "a",
                        "function": {"name": "read_file", "arguments": "{}"},
                    },
                ],
            }
        )
        self.trial.delta(
            {"tool_calls": [{"index": 1, "function": {"arguments": '"q":1}'}}]}
        )
        self.trial.end()
        self.trial.begin(
            {
                "messages": [
                    {"role": "tool", "tool_call_id": "old", "content": "private"},
                    {"role": "assistant", "content": "private"},
                    {"role": "tool", "tool_call_id": "b", "content": "found"},
                    {"role": "tool", "tool_call_id": "a", "content": "recipe"},
                ]
            }
        )
        events = self.events()
        self.assertEqual(events[0]["text"], "Summarize a recipe.")
        self.assertEqual(events[0]["attempt"], 2)
        self.assertEqual(
            [e["args"] for e in events if e["type"] == "call"], ["{}", '{"q":1}']
        )
        self.assertEqual(
            [(e["id"], e["text"]) for e in events if e["type"] == "result"],
            [("b", "found"), ("a", "recipe")],
        )
        self.assertNotIn("private", str(events))
        self.trial.close()
        self.assertFalse(self.trial.path.exists())

    def test_live_io_failure_cannot_fail_a_model_request_or_change_accounting(self):
        self.trial.close()
        with (
            patch("live.tempfile.NamedTemporaryFile", side_effect=OSError("private")),
            self.assertLogs("live", level="WARNING") as logs,
        ):
            self.trial = LiveTrial(
                self.root, "harbor-1234567890abcdef1234", "fruit", 1, self.root
            )
        self.assertNotIn("private", str(logs.output))
        self.trial.begin({})
        self.trial.delta({"content": "A"})
        self.trial.end()
        self.trial.close()

    def test_guest_token_echoed_across_chunks_or_by_a_tool_stays_private(self):
        self.trial.close()
        token = "ab11cd22" * 8
        self.trial = LiveTrial(
            self.root,
            "harbor-1234567890abcdef1234",
            "pie.v2",
            2,
            self.root,
            token=token,
        )
        self.trial.begin({})
        self.trial.delta({"content": "Key " + token[:21]})
        self.trial.delta({"content": token[21:] + "!"})
        self.trial.delta(
            {
                "tool_calls": [
                    {"id": "a", "function": {"name": "run_shell", "arguments": token}}
                ]
            }
        )
        self.trial.end()
        self.trial.begin(
            {
                "messages": [
                    {"role": "tool", "tool_call_id": "a", "content": "KEY=" + token}
                ]
            }
        )
        events = self.events()
        text = "".join(e["text"] for e in events if e["type"] == "text")
        self.assertEqual(text, "Key [redacted]!")
        self.assertNotIn(token, str(events))
        self.assertEqual(events[-2]["text"], "KEY=[redacted]")

    def test_size_cap_and_malformed_deltas_never_break_forwarding(self):
        self.trial.begin({})
        for value in [None, {}, {"tool_calls": [None, {"index": []}]}, {"content": 13}]:
            self.trial.delta(value)
        with patch("live.MAX_BYTES", 500):
            self.trial.delta({"content": "x" * 1000})
            self.trial.delta({"content": "late"})
            self.trial.end()
        self.assertEqual(self.events()[-1], {"type": "limit"})

    def test_real_meter_mirrors_deltas_without_touching_traffic_or_ledger(self):
        event = {
            "choices": [
                {"delta": {"content": "apple", "reasoning_content": "private"}}
            ],
            "usage": {"prompt_tokens": 30, "completion_tokens": 4},
        }
        reply = "data: " + json.dumps(event) + "\n\ndata: [DONE]\n\n"
        ledger = Ledger(self.root / "budget", 5)
        with (
            httpx.Client(trust_env=False) as guest,
            patch.dict(os.environ, OXEN_API_KEY="private"),
            patch(
                "meter.httpx.Client",
                return_value=httpx.Client(
                    transport=httpx.MockTransport(
                        lambda req: httpx.Response(200, text=reply)
                    )
                ),
            ),
            serve(ledger, live={"fruit": self.trial}) as (port, token),
        ):
            response = guest.post(
                f"http://127.0.0.1:{port}/fruit/v1/chat/completions",
                headers={"Authorization": "Bearer " + token},
                json={
                    "model": MODEL,
                    "stream": True,
                    "reasoning_effort": "low",
                    "max_tokens": 40,
                    "messages": [{"role": "user", "content": "private"}],
                },
            )
            self.assertEqual(response.text, reply)
        self.assertEqual(
            [e["type"] for e in self.events()], ["task", "turn", "text", "end"]
        )
        self.assertNotIn("private", self.trial.path.read_text())
        self.assertNotIn(token, self.trial.path.read_text())
        self.assertNotIn("apple", ledger.path.read_text())
        self.assertGreater(ledger.spent, 0)
        self.assertLess(ledger.spent, 1)
