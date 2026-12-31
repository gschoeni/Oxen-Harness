import json
import os
import threading
import unittest
from contextlib import nullcontext
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import patch

import suite


class SuiteTests(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.jobs = Path(temp.name)
        self.reports = self.jobs / "published"
        self.enterContext(patch.dict(os.environ, {"OXEN_BENCH_DIR": str(self.reports)}))

    def test_pinned_catalog_has_unique_tasks_and_scopes(self):
        self.assertEqual(len(suite.catalog()), 195)
        self.assertEqual(len(suite.eligible()), 185)
        self.assertNotIn("db-wal-recovery", suite.eligible())
        self.assertEqual(sum(s == "deep-swe" for s in suite.eligible().values()), 108)

    def finish(self, task="abs-stepped-slices", attempt=1, reward=0, effort="low"):
        job = self.jobs / f"samplea{attempt}_{task}"
        trial = job / f"{task}__trial{attempt}"
        trial.mkdir(parents=True)
        end = "2026-12-24T12:00:00Z"
        (job / "result.json").write_text(
            json.dumps({"finished_at": end, "n_total_trials": 1})
        )
        (trial / "result.json").write_text(
            json.dumps(
                {
                    "finished_at": end,
                    "task_name": "datacurve/" + task,
                    "trial_name": trial.name,
                    "reward_valid": reward is not None,
                    "verifier_result": {"rewards": {"reward": reward}},
                    "agent_info": {
                        "name": "oxen-harness",
                        "model_info": {"name": "deepseek-v4-1-flash"},
                    },
                    "agent_result": {
                        "n_input_tokens": 100,
                        "n_cache_tokens": 20,
                        "n_output_tokens": 6,
                        "metadata": {"reasoning_effort": effort},
                    },
                    "config": {"key": "private-value"},
                }
            )
        )

    def test_incremental_publish_separates_ungraded_and_preserves_valid_zeros(self):
        self.finish()
        self.finish("abs-module-cache-flags", reward=None)
        self.finish("fastapi-implicit-head-options", effort="high")
        (self.jobs / "samplea1_adaptive-rejection-sampler").mkdir()
        report = suite.publish(self.jobs, "sample", 3)
        self.assertFalse(report["comparable"])
        self.assertEqual(report["summary"]["scored"], 1)
        self.assertEqual(report["summary"]["passes"], 0)
        self.assertEqual(report["summary"]["ungraded"], 2)
        self.assertEqual(report["batch"]["pending"], ["adaptive-rejection-sampler"])
        self.assertEqual(
            report["batch"]["ungraded"],
            ["abs-module-cache-flags", "fastapi-implicit-head-options"],
        )
        self.assertEqual(len(report["rows"]), 1)
        self.assertNotIn("private-value", json.dumps(report))
        self.finish(attempt=2, reward=1)
        report = suite.publish(self.jobs, "sample", 3)
        self.assertEqual(report["summary"]["scored"], 2)
        self.assertEqual(report["summary"]["passes"], 1)
        self.assertEqual(len(list(self.reports.glob("*.json"))), 1)
        self.assertEqual(len(report["traces"]), 2)

    def test_incomplete_job_never_contributes_a_pass(self):
        self.finish(reward=1)
        path = self.jobs / "samplea1_abs-stepped-slices/result.json"
        path.write_text('{"finished_at":null}')
        report = suite.publish(self.jobs, "sample", 1)
        self.assertEqual(report["summary"]["scored"], 0)
        self.assertEqual(report["batch"]["pending"], ["abs-stepped-slices"])

    def test_fetch_only_pinned_task_files_and_reject_changed_content(self):
        data = b"[task]\n"
        tree = [
            {
                "path": "tasks/abs-stepped-slices/task.toml",
                "mode": "100644",
                "type": "blob",
                "sha": suite.blob_id(data),
            },
            {"path": "tasks/abs-stepped-slices/solution/solve.sh", "type": "blob"},
            {"path": "tasks/unselected/tests/file.py", "type": "blob"},
        ]
        target = self.jobs / "abs-stepped-slices/task.toml"
        with patch("suite.download", return_value=data) as fetch:
            suite.fetch_task(self.jobs, "abs-stepped-slices", "deep-swe", tree)
            suite.fetch_task(self.jobs, "abs-stepped-slices", "deep-swe", tree)
            fetch.assert_called_once()
            self.assertEqual(target.read_bytes(), data)
            target.write_text("local change")
            with self.assertRaisesRegex(ValueError, "mismatch"):
                suite.fetch_task(self.jobs, "abs-stepped-slices", "deep-swe", tree)

    def test_resume_skips_every_existing_attempt_including_failed_grades(self):
        self.finish(reward=0)
        self.finish("abs-module-cache-flags", reward=None)
        (self.jobs / "samplea1_adaptive-rejection-sampler").mkdir()
        queue = suite.planned(self.jobs, "sample", 3)
        self.assertEqual(len(queue), 3 * 185 - 3)
        self.assertEqual(sum(i == 1 for i, _ in queue), 182)
        self.assertIn((2, "abs-stepped-slices"), queue)
        self.assertNotIn((1, "abs-stepped-slices"), queue)
        with self.assertRaises(ValueError):
            suite.planned(self.jobs, "../sample", 1)

    def test_launch_isolates_credentials_and_only_uses_relay_for_offline_tasks(self):

        args = SimpleNamespace(
            tasks=self.jobs / "tasks",
            jobs=self.jobs,
            batch="sample",
            clean_images=False,
            sandbox_git_identity=True,
        )
        self.enterContext(
            patch.dict(
                os.environ,
                OXEN_API_KEY="private",
                DOCKER_DEFAULT_PLATFORM="linux/arm64",
            )
        )
        for slug, adapter, host in [
            ("abs-stepped-slices", "relay:OfflineOxen", "127.0.0.1"),
            ("regex-log", "oxen:Oxen", "host.docker.internal"),
        ]:
            task = args.tasks / slug
            task.mkdir(parents=True)
            (task / "task.toml").write_text(
                '[environment]\ndocker_image="test"\n[agent]\ntimeout_sec=900.0'
            )
            name = suite.job_name(args.batch, 1, slug)
            self.finish(slug)
            with patch(
                "suite.subprocess.run", return_value=SimpleNamespace(returncode=0)
            ) as launch:
                self.assertTrue(suite.run_one(args, 1, slug, 9191, "temporary"))
            command = launch.call_args.args[0]
            self.assertIn(adapter, command)
            self.assertNotIn("private", command)
            env = launch.call_args.kwargs["env"]
            self.assertNotIn("OXEN_API_KEY", env)
            self.assertEqual(env.get("OXEN_HARBOR_GIT_DEFAULTS"), "1")
            self.assertEqual(env["OXEN_HARBOR_KEY"], "temporary")
            self.assertEqual(env.get("OXEN_HARBOR_TIME_BUDGET_SECS"), "900")
            self.assertEqual(env["OXEN_HARBOR_URL"], f"http://{host}:9191/{name}/v1")
            self.assertEqual(
                env.get("DOCKER_DEFAULT_PLATFORM"),
                None if host == "127.0.0.1" else "linux/amd64",
            )

    def test_refresh_reuses_summaries_until_recording_changes(self):
        self.finish(reward=1)
        trial = self.jobs / "samplea1_abs-stepped-slices/abs-stepped-slices__trial1"
        recording = trial / "agent/trajectory.json"
        recording.parent.mkdir()
        recording.write_text('{"steps": []}')
        with patch("suite.trace_summary", wraps=suite.trace_summary) as summarize:
            suite.publish(self.jobs, "sample", 3)
            suite.publish(self.jobs, "sample", 3)
            self.assertEqual(summarize.call_count, 1)
            recording.write_text('{"steps":[{"source":"agent"}]}')
            report = suite.publish(self.jobs, "sample", 3)
            self.assertEqual(summarize.call_count, 2)
            self.assertEqual(report["traces"][trial.name]["rounds"], 1)

    def test_sandbox_identity_is_pinned_and_legacy_batches_keep_their_environment(self):
        exe = self.jobs / "agent"
        exe.write_bytes(b"release")
        self.assertTrue(suite.check_batch(self.jobs, "new", exe, 3))
        self.assertTrue(suite.check_batch(self.jobs, "new", exe, 3))
        path = self.jobs / "new.config.json"
        legacy = json.loads(path.read_text())
        del legacy["sandbox_git_identity"]
        path.write_text(json.dumps(legacy))
        self.assertFalse(suite.check_batch(self.jobs, "new", exe, 3))
        self.assertEqual(json.loads(path.read_text()), legacy)
        (self.jobs / "older.jsonl").touch()
        self.assertFalse(suite.check_batch(self.jobs, "older", exe, 3))

    def test_resume_rejects_reset_ledger_or_different_binary(self):
        exe = self.jobs / "oxen-harness"
        exe.write_bytes(b"build one")
        suite.check_batch(self.jobs, "sample", exe, 3)
        self.finish()
        with self.assertRaisesRegex(ValueError, "ledger"):
            suite.check_batch(self.jobs, "sample", exe, 3)
        (self.jobs / "sample.jsonl").write_text('{"charge":0.03}\n')
        suite.check_batch(self.jobs, "sample", exe, 3)
        exe.write_bytes(b"build two")
        with self.assertRaisesRegex(ValueError, "different"):
            suite.check_batch(self.jobs, "sample", exe, 3)

    def test_harbor_shortens_names_but_full_task_identity_still_matters(self):
        task = "dynamodb-toolbox-lazy-recursive-schemas"
        self.finish(task, reward=1)
        job = self.jobs / suite.job_name("sample", 1, task)
        path = next(job.glob("*/result.json"))
        trial = json.loads(path.read_text())
        short = "dynamodb-toolbox-lazy-recursive__abc1234"
        path.parent.rename(job / short)
        path = job / short / "result.json"
        trial["trial_name"] = short
        path.write_text(json.dumps(trial))
        report = suite.publish(self.jobs, "sample", 1)
        self.assertEqual(report["rows"][0][:3], [short, "deep-swe/" + task, 1])
        trial["task_name"] = "datacurve/abs-stepped-slices"
        path.write_text(json.dumps(trial))
        self.assertEqual(suite.publish(self.jobs, "sample", 1)["summary"]["scored"], 0)

    def test_timeout_grade_counts_without_fabricating_token_usage(self):
        self.finish()
        path = next(self.jobs.glob("samplea1_*/*/result.json"))
        trial = json.loads(path.read_text())
        trial["agent_result"] = {"metadata": {"reasoning_effort": "low"}}
        trial["exception_info"] = {
            "exception_type": "AgentTimeoutError",
            "exception_message": "private",
        }
        path.write_text(json.dumps(trial))
        record = suite.publish(self.jobs, "sample", 1)
        self.assertEqual(record["summary"], {"scored": 1, "passes": 0, "ungraded": 0})
        self.assertEqual(record["rows"][0][2:], [0, None, None, None])
        self.assertTrue(record["traces"][trial["trial_name"]]["interrupted"])
        self.assertNotIn("private", json.dumps(record))

    def simulated_batch(self, tasks, *, budget=5, workers=1):
        binary = self.jobs / "binary"
        binary.touch()
        for task in tasks:
            (self.jobs / task).mkdir()
            (self.jobs / task / "task.toml").write_text(
                '[environment]\ndocker_image="test"'
            )
            (self.jobs / task / "instruction.md").write_text("Private task " + task)
        self.enterContext(
            patch.dict(
                os.environ, {"OXEN_API_KEY": "fake", "OXEN_HARBOR_BINARY": str(binary)}
            )
        )
        self.enterContext(patch("suite.eligible", return_value=tasks))
        self.enterContext(
            patch(
                "suite.shutil.disk_usage",
                return_value=SimpleNamespace(free=64 * 1024**3),
            )
        )
        self.serve = self.enterContext(
            patch("meter.serve", return_value=nullcontext((1234, "temporary")))
        )
        return SimpleNamespace(
            jobs=self.jobs,
            tasks=self.jobs,
            batch="sample",
            attempts=1,
            workers=workers,
            model_concurrency=1,
            budget_usd=budget,
            clean_images=False,
        )

    def test_setup_failure_with_exit_zero_stops_new_jobs_but_preserves_grades(self):
        tasks = dict.fromkeys(
            [
                "abs-stepped-slices",
                "abs-module-cache-flags",
                "fastapi-implicit-head-options",
            ],
            "deep-swe",
        )
        args = self.simulated_batch(tasks)

        def launch(command, **_):
            task = Path(command[command.index("-p") + 1]).name
            self.finish(task, reward=0)
            if task == "abs-module-cache-flags":
                path = next((self.jobs / f"samplea1_{task}").glob("*/result.json"))
                path.write_text(
                    json.dumps(
                        {
                            "finished_at": "2026-12-24T12:00:00Z",
                            "agent_execution": None,
                            "verifier_result": None,
                            "exception_info": {
                                "exception_type": "RuntimeError",
                                "exception_message": "private",
                            },
                        }
                    )
                )
            return SimpleNamespace(returncode=0)

        with patch("suite.subprocess.run", side_effect=launch) as run:
            with self.assertRaisesRegex(RuntimeError, "failed to run"):
                suite.execute(args)
            self.assertEqual(run.call_count, 2)
            self.assertEqual(
                suite.planned(self.jobs, "sample", 1),
                [(1, "fastapi-implicit-head-options")],
            )
            self.assertEqual(
                json.loads(next(self.reports.glob("*.json")).read_text())["summary"],
                {"scored": 1, "passes": 0, "ungraded": 1},
            )

    def test_declared_storage_limits_overlap_without_skipping_work(self):
        args = self.simulated_batch(
            dict.fromkeys(["alpha", "beta"], "deep-swe"), workers=2
        )
        for task in ["alpha", "beta"]:
            with (self.jobs / task / "task.toml").open("a") as config:
                config.write("\nstorage_mb=3072\n")
        waits = []
        wait = suite.futures.wait

        def record_wait(pending, **kwargs):
            waits.append(len(pending))
            return wait(pending, **kwargs)

        with (
            patch(
                "suite.shutil.disk_usage",
                return_value=SimpleNamespace(free=21 * 1024**3),
            ),
            patch("suite.run_one", return_value=True) as launch,
            patch("suite.futures.wait", side_effect=record_wait),
        ):
            suite.execute(args)
        self.assertEqual([c.args[2] for c in launch.call_args_list], ["alpha", "beta"])
        self.assertEqual(waits, [1, 1])

    @patch("suite.shutil.disk_usage")
    def test_backfill_keeps_blocked_jobs_in_order_within_a_pass(self, usage):
        storage = {"running": 5, "large": 8, "medium": 6, "small": 3}
        queue = dict(
            enumerate([(1, "large"), (1, "medium"), (1, "small"), (2, "small")])
        )
        usage.return_value.free = suite.DISK_FLOOR + 8
        self.assertEqual(
            suite.pop_ready(queue, {"running"}, storage, self.jobs, workers=4),
            (1, "small"),
        )
        usage.assert_called_once_with(self.jobs)
        # A retry must not jump ahead just because it is small.
        self.assertIsNone(
            suite.pop_ready(queue, {"running"}, storage, self.jobs, workers=4)
        )
        self.assertEqual(
            list(queue.values()), [(1, "large"), (1, "medium"), (2, "small")]
        )
        self.assertEqual(
            suite.pop_ready(queue, set(), storage, self.jobs, workers=4), (1, "large")
        )

    def test_worker_refills_before_slow_peer_finishes(self):
        tasks = dict.fromkeys(["slow", "short", "replacement"], "deep-swe")
        args = self.simulated_batch(tasks, workers=2)
        overlap = threading.Barrier(2, timeout=5)

        def run_one(args, attempt, task, *_):
            if task != "short":
                overlap.wait()
            return True

        with patch("suite.run_one", side_effect=run_one) as run:
            suite.execute(args)
        self.assertCountEqual([c.args[2] for c in run.call_args_list], list(tasks))

    @patch("suite.shutil.disk_usage")
    def test_small_jobs_cannot_keep_overtaking_the_oldest_job(self, usage):
        usage.return_value.free = suite.DISK_FLOOR + 10
        storage = {"busy": 6, "large": 9, "small": 2, "later": 1}
        queue = dict(enumerate([(1, "large"), (1, "small"), (1, "later")]))
        self.assertEqual(
            suite.pop_ready(queue, {"busy"}, storage, self.jobs, workers=2),
            (1, "small"),
        )
        self.assertIsNone(
            suite.pop_ready(queue, {"busy"}, storage, self.jobs, workers=2)
        )
        self.assertEqual(
            suite.pop_ready(queue, set(), storage, self.jobs, workers=2), (1, "large")
        )
        self.assertEqual(list(queue.values()), [(1, "later")])

    def test_disk_pressure_drains_workers_and_publishes_before_stopping(self):
        args = self.simulated_batch(
            dict.fromkeys(["alpha", "beta"], "deep-swe"), workers=2
        )

        def launch(args, attempt, task, *_):
            self.finish(task, reward=0)
            return True

        with (
            patch(
                "suite.shutil.disk_usage",
                side_effect=[SimpleNamespace(free=n * 1024**3) for n in [30, 12, 13]],
            ),
            patch("suite.run_one", side_effect=launch) as run,
            self.assertRaisesRegex(RuntimeError, "GiB"),
        ):
            suite.execute(args)
        self.assertEqual(run.call_count, 1)
        self.assertEqual(suite.planned(self.jobs, "sample", 1), [(1, "beta")])
        record = json.loads(next(self.reports.glob("*.json")).read_text())
        self.assertEqual(record["summary"], {"scored": 1, "passes": 0, "ungraded": 0})
        self.assertEqual(record["batch"]["pending"], [])

    def test_disk_pressure_clears_after_running_job_cleans_up(self):
        args = self.simulated_batch(
            dict.fromkeys(["alpha", "beta"], "deep-swe"), workers=2
        )
        with (
            patch(
                "suite.shutil.disk_usage",
                side_effect=[SimpleNamespace(free=n * 1024**3) for n in [30, 12, 30]],
            ),
            patch("suite.run_one", return_value=True) as run,
        ):
            suite.execute(args)
        self.assertEqual(run.call_count, 2)

    def test_capped_batch_stops_before_starting_a_container(self):
        args = self.simulated_batch({"abs-stepped-slices": "deep-swe"}, budget=1.25)
        (self.jobs / "sample.jsonl").write_text(
            '{"job":"older","status":502,"charge":1}\n'
        )
        with patch("suite.run_one") as run:
            with self.assertRaisesRegex(RuntimeError, "spending limit"):
                suite.execute(args)
            run.assert_not_called()

    def test_workers_overlap_even_when_only_one_model_stream_is_allowed(self):
        tasks = {"alpha": "deep-swe", "beta": "terminal-bench-2.1"}
        args = self.simulated_batch(tasks, workers=2)
        overlap = threading.Barrier(2, timeout=5)

        def run_one(args, attempt, task, *_):
            name = suite.job_name(args.batch, attempt, task)
            live = self.serve.call_args.kwargs["live"]
            self.assertIn("Private task " + task, live[name].path.read_text())
            overlap.wait()
            return True

        with patch("suite.run_one", side_effect=run_one) as run:
            suite.execute(args)
        self.assertEqual(self.serve.call_args.kwargs["live"], {})
        self.assertFalse(list(self.jobs.glob("*.live")))
        self.assertEqual(self.serve.call_args.kwargs["model_concurrency"], 1)
        self.assertCountEqual([c.args[2] for c in run.call_args_list], list(tasks))

    @patch("suite.shutil.disk_usage")
    def test_resume_keeps_two_attempts_of_one_image_from_overlapping(self, usage):
        queue = dict(enumerate([(2, "slow"), (2, "ready"), (3, "slow")]))
        storage = {"slow": 100, "ready": 200}
        usage.return_value.free = suite.DISK_FLOOR + 299
        self.assertIsNone(
            suite.pop_ready(queue, {"slow"}, storage, self.jobs, workers=2)
        )
        self.assertEqual(list(queue.values()), [(2, "slow"), (2, "ready"), (3, "slow")])
        usage.return_value.free += 1
        self.assertEqual(
            suite.pop_ready(queue, {"slow"}, storage, self.jobs, workers=2),
            (2, "ready"),
        )
        self.assertIsNone(
            suite.pop_ready(queue, {"slow"}, storage, self.jobs, workers=2)
        )
        self.assertEqual(
            suite.pop_ready(queue, set(), storage, self.jobs, workers=2), (2, "slow")
        )
        self.assertEqual(list(queue.values()), [(3, "slow")])
