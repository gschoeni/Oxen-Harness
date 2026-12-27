"""Harbor 0.31 agent for a pinned Linux oxen-harness and a sandbox model proxy."""

import asyncio
import os
import shlex
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.parse import urlsplit

from harbor.agents.base import BaseAgent
from harbor.agents.capabilities import AgentCapabilities
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext
from harbor.models.trajectories.trajectory import Trajectory

BINARY = "/tmp/oxen-harness"
TASK = "/tmp/oxen-task.txt"
TRACE = "/tmp/oxen-trajectory.json"


# Disposable guests can have neither a local Git identity nor a usable
# hostname. Supply missing defaults only for this process and its children.
GIT_DEFAULTS = """
if git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    if ! git config --get user.name >/dev/null; then
        git config --get author.name >/dev/null || export GIT_AUTHOR_NAME="${GIT_AUTHOR_NAME-Oxen Harness}"
        git config --get committer.name >/dev/null || export GIT_COMMITTER_NAME="${GIT_COMMITTER_NAME-Oxen Harness}"
    fi
    if ! git config --get user.email >/dev/null; then
        git config --get author.email >/dev/null || export GIT_AUTHOR_EMAIL="${GIT_AUTHOR_EMAIL-agent@oxen.invalid}"
        git config --get committer.email >/dev/null || export GIT_COMMITTER_EMAIL="${GIT_COMMITTER_EMAIL-agent@oxen.invalid}"
    fi
fi
"""


def sandbox_env():
    url = os.environ.get("OXEN_HARBOR_URL", "")
    key = os.environ.get("OXEN_HARBOR_KEY", "")
    parts = urlsplit(url)
    if (
        parts.scheme not in {"http", "https"}
        or not parts.hostname
        or parts.hostname.rstrip(".") == "hub.oxen.ai"
        or parts.username is not None
        or not key
        or key == os.environ.get("OXEN_API_KEY")
    ):
        raise ValueError(
            "Use OXEN_HARBOR_URL and OXEN_HARBOR_KEY for a sandbox meter and a disposable key"
        )
    return {
        "OXEN_BASE_URL": url,
        "OXEN_API_KEY": key,
        "OXEN_HARNESS_DIR": "/tmp/oxen-state",
        "NO_COLOR": "1",
    }


class Oxen(BaseAgent):
    capabilities = AgentCapabilities(atif=True)
    _time_budget: str | None = None

    @staticmethod
    def name() -> str:
        return "oxen-harness"

    def version(self) -> str | None:
        return getattr(self, "_version", None)

    async def setup(self, environment: BaseEnvironment) -> None:
        binary = Path(os.environ["OXEN_HARBOR_BINARY"]).resolve(strict=True)
        await environment.upload_file(binary, BINARY)
        # Resuming a pinned build must still work with an older CLI.
        probe = f"chmod 755 {BINARY} && {BINARY} --version"
        budget = os.environ.get("OXEN_HARBOR_TIME_BUDGET_SECS")
        if budget:
            probe += f" && {BINARY} --help"
        result = await environment.exec(probe)
        if result.return_code:
            raise RuntimeError(
                f"Cannot run {binary} in the task environment (exit {result.return_code})"
            )
        version, _, help_text = result.stdout.partition("\n")
        self._version = version.strip().removeprefix("oxen-harness ")
        self._time_budget = budget if "--time-budget-secs" in help_text else None

    async def _download_trace(self, environment):
        # Never expose an empty reservation or torn checkpoint to live reports.
        with TemporaryDirectory(dir=self.logs_dir) as tmp:
            target = Path(tmp) / "trajectory.json"
            await environment.download_file(TRACE, target)
            trace = Trajectory.model_validate_json(target.read_bytes())
            target.replace(self.logs_dir / "trajectory.json")
            return trace

    async def _recover_trace(self, environment):
        try:
            await asyncio.wait_for(self._download_trace(environment), timeout=5)
        except Exception as error:  # noqa: BLE001 - cancellation takes precedence over all download failures
            # Validation errors can include private tool arguments.
            self.logger.warning(
                "Could not recover trajectory (%s)", type(error).__name__
            )

    async def run(
        self,
        instruction: str,
        environment: BaseEnvironment,
        context: AgentContext,
        *,
        local_port: int | None = None,
    ) -> None:
        if not self.model_name:
            raise ValueError("Choose the model with -m")
        context.metadata = {
            **(context.metadata or {}),
            "reasoning_effort": os.environ.get("OXEN_HARBOR_REASONING_EFFORT"),
        }
        env = sandbox_env()
        if local_port is not None:
            env["OXEN_BASE_URL"] = f"http://127.0.0.1:{local_port}/v1"
            env["OXEN_API_KEY"] = "local"
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "instruction.txt"
            path.write_text(instruction, encoding="utf-8")
            await environment.upload_file(path, TASK)
        args = [
            BINARY,
            "--model",
            self.model_name,
            "--coding",
            "--yolo",
            "--trajectory",
            TRACE,
        ]
        if self._time_budget:
            args.extend(["--time-budget-secs", self._time_budget])
        for flag in ("context-window", "max-output-tokens", "reasoning-effort"):
            value = os.environ.get("OXEN_HARBOR_" + flag.upper().replace("-", "_"))
            if value:
                args.extend(["--" + flag, value])
        command = f"{shlex.join(args)} -p < {TASK} > /tmp/oxen-stdout.log 2> /tmp/oxen-stderr.log"
        if os.environ.get("OXEN_HARBOR_GIT_DEFAULTS") == "1":
            command = GIT_DEFAULTS + command
        result = None
        try:
            result = await environment.exec(command, env=env)
            failure = f"oxen-harness exited {result.return_code}. See {self.logs_dir}/stderr.log"
            await environment.download_file(
                "/tmp/oxen-stderr.log", self.logs_dir / "stderr.log"
            )
            trace = await self._download_trace(environment)
        except (asyncio.CancelledError, TimeoutError):
            # A deadline can also interrupt the log transfers after exec.
            await self._recover_trace(environment)
            raise
        except Exception as error:
            if result is not None and result.return_code:
                raise RuntimeError(
                    f"{failure}. Could not collect complete logs"
                ) from error
            raise
        if metrics := trace.final_metrics:
            context.n_input_tokens = metrics.total_prompt_tokens
            context.n_output_tokens = metrics.total_completion_tokens
            context.n_cache_tokens = metrics.total_cached_tokens
        if result.return_code:
            raise RuntimeError(failure)
