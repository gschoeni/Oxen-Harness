import json
import os
import subprocess
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import run


class RunTests(unittest.TestCase):
    def test_report_contains_only_this_batch_and_only_after_grading(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            runs = root / "runs"
            jobs = root / "jobs"
            tasks = [root / "regex-log", root / "cancel-async-tasks"]
            for task in tasks:
                task.mkdir()
                (task / "task.toml").touch()
            (jobs / "another-run").mkdir(parents=True)

            def grade(cmd, *, check, env):
                self.assertTrue(check)
                self.assertEqual(env["OXEN_HARBOR_REASONING_EFFORT"], "low")
                self.assertEqual(cmd[:4], ["harbor", "run", "-a", "oxen:Oxen"])
                self.assertEqual(cmd[cmd.index("-k") + 1], "1")
                task = Path(cmd[cmd.index("-p") + 1]).name
                job = (
                    Path(cmd[cmd.index("--jobs-dir") + 1])
                    / cmd[cmd.index("--job-name") + 1]
                )
                trial = job / (task + "__mock")
                trial.mkdir(parents=True)
                end = "2026-12-24T12:00:00Z"
                (job / "result.json").write_text(json.dumps({"finished_at": end}))
                result = {
                    "task_name": "terminal-bench/" + task,
                    "trial_name": trial.name,
                    "finished_at": end,
                    "reward_valid": True,
                    "verifier_result": {"rewards": {"reward": 0}},
                }
                (trial / "result.json").write_text(json.dumps(result))
                self.assertFalse(runs.exists())

            with (
                patch.dict(
                    os.environ,
                    {"OXEN_BENCH_DIR": str(runs), "OXEN_BENCH_JOBS": str(jobs)},
                    clear=True,
                ),
                patch("run.subprocess.run", side_effect=grade) as harbor,
            ):
                with self.assertRaises(SystemExit):
                    run.main([str(tasks[0]), str(root)])
                harbor.assert_not_called()
                harbor.side_effect = subprocess.CalledProcessError(1, "harbor")
                with self.assertRaises(subprocess.CalledProcessError):
                    run.main([str(tasks[0])])
                self.assertFalse(runs.exists())
                harbor.side_effect = grade
                run.main(list(map(str, tasks)))
                (report,) = runs.glob("*.json")
                summary = json.loads(report.read_text())["summary"]
                self.assertEqual(summary["scored"], 2)
                self.assertEqual(summary["passes"], 0)
