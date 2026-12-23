import json
import os
import subprocess
import sys
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

from report import Trial, from_result, summarize


def trial(task, reward=1):
    return Trial("oxen", "trial", task, reward, 1000, 900, 200)


class ReportTests(unittest.TestCase):
    def test_job_report_updates_bench_once_and_keeps_raw_data_private(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            shared = root / "runs"
            job = root / "job"
            trial = job / "regex-log__123abcd"
            (trial / "agent").mkdir(parents=True)
            (job / "result.json").write_text('{"finished_at":"2026-12-24T12:00:00Z"}')
            result = {
                "task_name": "terminal-bench/regex-log",
                "trial_name": trial.name,
                "finished_at": "2026-12-24T12:00:00Z",
                "agent_info": {
                    "name": "oxen-harness",
                    "model_info": {"name": "deepseek-v4-1-flash"},
                },
                "reward_valid": True,
                "verifier_result": {
                    "rewards": {"reward": 0, "f2p_passed": "never-include"}
                },
                "agent_result": {
                    "n_input_tokens": 99,
                    "n_cache_tokens": 70,
                    "n_output_tokens": 8,
                    "metadata": {"reasoning_effort": "low"},
                },
                "config": {"token": "never-include"},
            }
            (trial / "result.json").write_text(json.dumps(result))
            trace = {
                "steps": [
                    {
                        "source": "agent",
                        "step_id": 2,
                        "message": "never-include",
                        "tool_calls": [
                            {
                                "tool_call_id": "1",
                                "function_name": "run_shell",
                                "arguments": {"command": "echo never-include"},
                            }
                        ],
                    }
                ]
            }
            (trial / "agent/trajectory.json").write_text(json.dumps(trace))

            def run(*args):
                return subprocess.run(
                    [
                        sys.executable,
                        str(Path(__file__).with_name("report.py").resolve()),
                        str(job),
                        *args,
                    ],
                    cwd=root,
                    capture_output=True,
                    text=True,
                    check=True,
                    env={**os.environ, "OXEN_BENCH_DIR": str(shared)},
                )

            run("--no-bench")
            self.assertFalse(shared.exists())
            for _ in range(2):
                self.assertEqual(json.loads(run().stdout.split(" ", 1)[1])["scored"], 1)
            (report,) = shared.glob("*.json")
            raw = report.read_text()
            self.assertNotIn("never-include", raw)
            self.assertNotIn(tmp, raw)
            data = json.loads(raw)
            self.assertEqual(
                data["rows"],
                [[trial.name, "terminal-bench-2.1/regex-log", 0, 99, 70, 8]],
            )
            self.assertEqual(data["traces"][trial.name]["steps"][0][2], "echo")
            (job / "result.json").write_text(
                '{"finished_at":"2026-12-24T12:00:00Z","n_total_trials":2}'
            )
            with self.assertRaises(subprocess.CalledProcessError):
                run()
            (job / "result.json").write_text('{"finished_at":null}')
            with self.assertRaises(subprocess.CalledProcessError):
                run()
            self.assertEqual(report.read_text(), raw)

    def test_attempts_tasks_and_suites_are_weighted_separately(self):
        rows = [
            trial("terminal/a"),
            trial("terminal/a", 0),
            trial("terminal/b"),
            trial("deep/c", 0),
        ]
        stats = summarize(rows)
        self.assertEqual(stats["score"], 0.375)
        self.assertEqual(stats["passes"], 2)
        self.assertEqual(stats["scored"], 4)
        self.assertAlmostEqual(
            stats["usd"], (100 * 0.13 + 900 * 0.002 + 200 * 0.59) / 1e6
        )
        self.assertEqual(stats["output"], 200)

    def test_ungraded_trials_are_visible_and_missing_tasks_block_a_score(self):
        rows = [trial("terminal/a"), trial("deep/b", None)]
        stats = summarize(rows)
        self.assertIsNone(stats["score"])
        self.assertEqual(stats["ungraded"], 1)
        rows.append(trial("deep/b", 0))
        self.assertEqual(summarize(rows)["score"], 0.5)

    def test_valid_failure_counts_even_if_the_cli_did_not_export_usage(self):
        result = {
            "task_name": "datacurve/example",
            "trial_name": "attempt",
            "reward_valid": True,
            "verifier_result": {"rewards": {"reward": 0.0}},
            "agent_result": None,
        }
        row = from_result("local", result)
        self.assertEqual(row.task, "deep-swe/example")
        stats = summarize([row])
        self.assertEqual(stats["score"], 0)
        self.assertIsNone(stats["usd"])
        result["reward_valid"] = False
        self.assertIsNone(from_result("local", result).reward)

    def test_mixed_models_and_bad_cache_counts_are_rejected(self):
        with self.assertRaises(ValueError):
            from_result("local", {"agent_info": {"model_info": {"name": "other"}}})
        with self.assertRaises(ValueError):
            summarize([Trial("oxen", "one", "deep/a", 0, 50, 60, 10)])
