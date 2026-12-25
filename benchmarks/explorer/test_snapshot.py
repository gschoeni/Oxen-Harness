import unittest

from snapshot import activity


class PrivacyTests(unittest.TestCase):
    def test_extracts_only_structured_activity(self):
        secret = "do-not-record-this"
        step = {
            "step_id": 4,
            "source": "agent",
            "message": secret,
            "tool_calls": [
                {
                    "tool_call_id": "a",
                    "function_name": "run_shell",
                    "arguments": {"command": "python -m pytest " + secret},
                },
                {
                    "tool_call_id": "b",
                    "function_name": "write_file",
                    "arguments": {"path": "/Users/private/secret", "content": secret},
                },
            ],
            "observation": {
                "results": [
                    {"source_call_id": "b", "content": "tool error: " + secret},
                    {"source_call_id": "a", "content": "exit_code: 0\\n" + secret},
                ]
            },
        }
        rows = activity([step])
        self.assertNotIn(secret, str(rows))
        self.assertNotIn("/Users", str(rows))
        self.assertEqual(rows[0][2:4], ["pytest", "Exit 0"])
        self.assertEqual(rows[1][3], "Tool error")


class ReleaseTests(unittest.TestCase):
    def test_match_official_attempts_including_reused_trials_without_counting_infra(
        self,
    ):
        import csv
        import gzip
        import tempfile
        from pathlib import Path

        from snapshot import MODEL, released_trials

        with tempfile.TemporaryDirectory() as tmp:
            file = Path(tmp) / "trials.csv.gz"
            catalog = [{"task": "regex-log", "suite": "terminal-bench-2.1"}]
            info = {"sample": {"passes": 2, "count": 3}}

            def extract(attempts):
                with gzip.open(file, "wt", newline="") as f:
                    writer = csv.writer(f)
                    writer.writerow(
                        [
                            "model",
                            "effort",
                            "harness",
                            "benchmark",
                            "task",
                            "verdict",
                            "cost_known",
                            "attempt",
                            "input_tokens",
                            "cached_tokens",
                            "output_tokens",
                            "trial",
                            "run_id",
                            "calls",
                            "harness_version",
                        ]
                    )
                    for i, verdict in attempts:
                        writer.writerow(
                            [
                                MODEL,
                                "low",
                                "sample",
                                "terminal-bench-2.1",
                                "regex-log",
                                verdict,
                                "yes",
                                i,
                                10,
                                5,
                                2,
                                f"id{i}",
                                "run",
                                8,
                                "1",
                            ]
                        )
                return released_trials(
                    file, catalog, info, {"terminal-bench-2.1/regex-log"}
                )

            scored = [(1, "pass"), (2, "fail"), (3, "pass")]
            cells, rows, links = extract([(1, "infra-excluded"), *scored])
            self.assertEqual(
                cells["sample"], [[2, 3 * (5 * 130 + 5 * 2 + 2 * 590), 30, 15, 6]]
            )
            self.assertEqual(len(rows), 3)
            self.assertEqual(set(links), {"id1", "id2", "id3"})
            with self.assertRaisesRegex(ValueError, "Incomplete public coverage"):
                extract(scored[:2])
            with self.assertRaisesRegex(ValueError, "Unexpected scored attempt"):
                extract([*scored, scored[0]])
            with self.assertRaisesRegex(ValueError, "Board totals disagree"):
                extract([*scored[:2], (3, "fail")])
