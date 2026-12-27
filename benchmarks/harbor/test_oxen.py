import json
import os
import subprocess
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import AsyncMock, patch

from harbor.models.agent.context import AgentContext
from harbor.models.trajectories.trajectory import Trajectory

from oxen import GIT_DEFAULTS, Oxen


class AgentTests(unittest.IsolatedAsyncioTestCase):
    def test_sandbox_commits_work_without_global_git_config_or_overriding_identity(
        self,
    ):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            env = {"HOME": tmp, "PATH": os.environ["PATH"], "GIT_CONFIG_NOSYSTEM": "1"}

            def run(*args):
                return subprocess.check_output(
                    args, cwd=root, env=env, text=True
                ).strip()

            run("git", "init", "-q")
            config = (root / ".git/config").read_bytes()
            run("sh", "-ec", GIT_DEFAULTS + "git commit -q --allow-empty -m first")
            self.assertEqual(
                run("git", "log", "-1", "--format=%ae %ce"),
                "agent@oxen.invalid agent@oxen.invalid",
            )
            self.assertEqual((root / ".git/config").read_bytes(), config)
            self.assertFalse((root / ".gitconfig").exists())
            run("git", "config", "author.email", "writer@example.org")
            run("git", "config", "committer.name", "Maintainer")
            run("sh", "-ec", GIT_DEFAULTS + "git commit -q --allow-empty -m roles")
            self.assertEqual(
                run("git", "log", "-1", "--format=%an %ae %cn %ce"),
                "Oxen Harness writer@example.org Maintainer agent@oxen.invalid",
            )
            run("git", "config", "--unset", "author.email")
            run("git", "config", "--unset", "committer.name")
            run("git", "config", "user.name", "Existing Name")
            run("git", "config", "user.email", "chosen@example.org")
            env["GIT_AUTHOR_NAME"] = "Override"
            run("sh", "-ec", GIT_DEFAULTS + "git commit -q --allow-empty -m second")
            self.assertEqual(
                run("git", "log", "-1", "--format=%an %ae %cn"),
                "Override chosen@example.org Existing Name",
            )

    async def test_prompt_is_data_and_token_totals_reach_harbor(self):
        with (
            TemporaryDirectory() as tmp,
            patch.dict(
                "os.environ",
                {
                    "OXEN_HARBOR_URL": "http://meter:8000/v1",
                    "OXEN_HARBOR_KEY": "dummy-key",
                    "OXEN_HARBOR_BINARY": str(Path(tmp) / "binary"),
                    "OXEN_HARBOR_REASONING_EFFORT": "low",
                    "OXEN_HARBOR_TIME_BUDGET_SECS": "900",
                    "OXEN_HARBOR_GIT_DEFAULTS": "0",
                },
            ),
        ):
            root = Path(tmp)
            (root / "binary").touch()
            agent = Oxen(logs_dir=root, model_name="model", skip_model_parsing=True)
            env = AsyncMock()
            env.exec.return_value.return_code = 0
            env.exec.return_value.stdout = "oxen-harness 0.0.16"
            await agent.setup(env)
            prompt = "Task; echo $TOKEN\n'quoted'"

            def download(source_path, target_path):
                Path(target_path).write_text(
                    json.dumps(
                        {
                            "schema_version": "ATIF-v1.6",
                            "session_id": "t",
                            "agent": {
                                "name": "oxen-harness",
                                "version": "0.0.16",
                                "model_name": "model",
                            },
                            "steps": [
                                {"step_id": 1, "source": "user", "message": prompt}
                            ],
                            "final_metrics": {
                                "total_prompt_tokens": 9,
                                "total_completion_tokens": 3,
                                "total_cached_tokens": 2,
                            },
                        }
                    )
                )

            env.download_file.side_effect = download
            context = AgentContext()
            await agent.run(prompt, env, context)
            self.assertEqual(context.metadata["reasoning_effort"], "low")
            command = env.exec.call_args.args[0]
            self.assertNotIn(GIT_DEFAULTS, command)
            self.assertNotIn(prompt, command)
            self.assertNotIn("dummy-key", command)
            self.assertIn("--coding", command)
            self.assertNotIn("--time-budget-secs", command)
            env.exec.return_value.stdout = (
                "oxen-harness 0.0.16\n  --time-budget-secs <SECONDS>"
            )
            await agent.setup(env)
            self.assertIn("--help", env.exec.call_args.args[0])
            self.assertEqual(agent.version(), "0.0.16")
            os.environ["OXEN_HARBOR_GIT_DEFAULTS"] = "1"
            await agent.run(prompt, env, context)
            self.assertTrue(env.exec.call_args.args[0].startswith(GIT_DEFAULTS))
            self.assertIn("--time-budget-secs 900", env.exec.call_args.args[0])
            self.assertEqual(
                (
                    context.n_input_tokens,
                    context.n_output_tokens,
                    context.n_cache_tokens,
                ),
                (9, 3, 2),
            )
            Trajectory.model_validate_json((root / "trajectory.json").read_bytes())

    async def test_early_cli_failure_preserves_exit_code_without_a_trace(self):
        with (
            TemporaryDirectory() as tmp,
            patch.dict(
                "os.environ",
                {
                    "OXEN_HARBOR_URL": "http://meter:8000/v1",
                    "OXEN_HARBOR_KEY": "dummy-key",
                },
            ),
        ):
            agent = Oxen(
                logs_dir=Path(tmp), model_name="model", skip_model_parsing=True
            )
            env = AsyncMock()
            env.exec.return_value.return_code = 2
            env.download_file.side_effect = [None, FileNotFoundError("no trace")]
            with self.assertRaisesRegex(RuntimeError, "exited 2.*stderr.log"):
                await agent.run("task", env, AgentContext())

    async def test_rejects_provider_credentials_at_the_sandbox_boundary(self):
        with (
            TemporaryDirectory() as tmp,
            patch.dict(
                "os.environ",
                {
                    "OXEN_HARBOR_URL": "https://hub.oxen.ai/api/ai",
                    "OXEN_HARBOR_KEY": "dummy-key",
                },
            ),
        ):
            agent = Oxen(
                logs_dir=Path(tmp), model_name="model", skip_model_parsing=True
            )
            env = AsyncMock()
            with self.assertRaisesRegex(ValueError, "sandbox"):
                await agent.run("task", env, AgentContext())
            env.exec.assert_not_awaited()

    async def test_cancellation_collects_only_valid_partial_traces_and_stays_cancelled(
        self,
    ):
        import asyncio

        trial = json.dumps(
            {
                "schema_version": "ATIF-v1.6",
                "session_id": "partial",
                "agent": {
                    "name": "oxen-harness",
                    "version": "1",
                    "model_name": "model",
                },
                "steps": [{"step_id": 1, "source": "user", "message": "Read"}],
            }
        )
        for data, phase in [
            (trial, "exec"),
            (trial, "stderr"),
            ("{", "exec"),
            ("", "exec"),
        ]:
            with (
                TemporaryDirectory() as tmp,
                patch.dict(
                    "os.environ",
                    {
                        "OXEN_HARBOR_URL": "http://meter:8000/v1",
                        "OXEN_HARBOR_KEY": "dummy-key",
                    },
                ),
            ):
                root = Path(tmp)
                agent = Oxen(logs_dir=root, model_name="model", skip_model_parsing=True)
                env = AsyncMock()
                if phase == "exec":
                    env.exec.side_effect = asyncio.CancelledError
                else:
                    env.exec.return_value.return_code = 0

                def download(source_path, target_path, data=data):
                    if "stderr" in source_path:
                        raise asyncio.CancelledError
                    Path(target_path).write_text(data)

                env.download_file.side_effect = download
                context = AgentContext()
                with self.assertRaises(asyncio.CancelledError):
                    await agent.run("task", env, context)
                self.assertEqual((root / "trajectory.json").is_file(), data == trial)
                self.assertIsNone(context.n_input_tokens)
                env.exec.assert_awaited_once()
