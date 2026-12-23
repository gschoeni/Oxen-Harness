"""Stage only the two community files locally. Never publishes or launches an evaluation."""

import argparse
import hashlib
import json
import re
import shutil
import tarfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
REPO = "https://github.com/gschoeni/Oxen-Harness"
BINARY = "<install>/oxen-harness-<version>-x86_64-unknown-linux-gnu/oxen-harness"


def build(archive: Path) -> dict:
    match = re.fullmatch(
        r"oxen-harness-(\d+\.\d+\.\d+)-x86_64-unknown-linux-gnu\.tar\.gz", archive.name
    )
    if not match or tuple(map(int, match[1].split("."))) <= (0, 0, 16):
        raise ValueError(
            "Use a stable x86_64 Linux CLI archive newer than 0.0.16. Earlier builds lack headless ATIF."
        )
    binary = archive.name.removesuffix(".tar.gz") + "/oxen-harness"
    with tarfile.open(archive, "r:gz") as bundle:
        entries = [member for member in bundle if member.name == binary]
        if len(entries) != 1 or not entries[0].isfile() or not entries[0].mode & 0o111:
            raise ValueError(f"Expected one executable at {binary}")
    with archive.open("rb") as source:
        digest = hashlib.file_digest(source, "sha256").hexdigest()
    return {
        "schema": 1,
        "id": "oxen-harness",
        "display": "Oxen Harness",
        "vendor": "Oxen.ai",
        "homepage": REPO,
        "license": "Apache-2.0",
        "logo": "logo.png",
        "version": match[1],
        "install": {
            "release": {
                "url": f"{REPO}/releases/download/cli-v<version>/oxen-harness-<version>-x86_64-unknown-linux-gnu.tar.gz",
                "sha256": digest,
                "unpack": "all",
            },
            "system_packages": ["curl", "coreutils", "tar"],
        },
        "version_command": f"{BINARY} --version",
        "wire_api": "openai-chat-reasoning-content",
        "key_env": "OXEN_API_KEY",
        "env": {"OXEN_HARNESS_DIR": "/tmp/oxen-state", "NO_COLOR": "1"},
        "run": (
            f"{BINARY} --coding --yolo --base-url '<base_url>' --model '<model>' "
            "--context-window <context_window> --max-output-tokens <reply_room> "
            "--reasoning-effort '<effort>' --trajectory <logs>/trajectory.json "
            "--print < <task_file> > <logs>/stdout.log 2> <logs>/stderr.log"
        ),
        "trajectory": "atif",
        "board": {
            "command": "oxen-harness --coding --yolo --model <model> --reasoning-effort <effort> --print <task>",
            "wire_api": "Streaming Chat Completions. DeepSeek V4.1 Flash receives its reasoning_content back on tool follow-ups within the current turn if it fits.",
            "deviations": "Fresh state, built-in unattended coding profile, prompt on stdin. The meter supplies the endpoint, key, effort, window and reply room. Native ATIF. No extra prompt or verifier.",
        },
        "settings": {
            "context_window": {
                "given": True,
                "path": ["run"],
                "assumes": "Explicit --context-window in tokens.",
                "source": "crates/harness-cli/src/headless.rs, Headless::apply",
            },
            "output_limit": {
                "given": True,
                "path": ["run"],
                "sends": "max_tokens is the smaller of the longest reply and one quarter of the context window.",
                "source": "crates/harness-cli/src/headless.rs and crates/harness-agent/src/agent/call.rs",
            },
            "input_modalities": {
                "given": False,
                "why": "Uses the task text. No modality override.",
                "source": "crates/harness-cli/src/commands/print.rs",
            },
            "compaction": {
                "trigger": "Estimated input exceeds the window less reply reserve or the resident character cap.",
                "method": "Reduce prior tool output and compact older turns into a summary while retaining recent turns.",
                "source": "crates/harness-agent/src/agent/compaction.rs and crates/harness-agent/src/budget.rs",
            },
            "effort": {
                "path": ["run"],
                "sends": "reasoning_effort on model calls, including summary requests.",
                "source": "crates/harness-cli/src/headless.rs, Headless::apply",
            },
            "sampling": {
                "sends": "No temperature or top_p override.",
                "source": "crates/harness-llm/src/types.rs, ChatRequest",
            },
            "disabled": [],
            "tools": {
                "default": "Built-in --coding profile with file reading, editing, writing, file discovery, search, original output retrieval, shell, task output and task cancellation.",
                "source": "crates/harness-cli/src/endpoint.rs, coding_tools and editing_tools",
            },
            "instructions": {
                "files": "Shipped coding prompt plus workspace conventions and project context as discovered by the CLI.",
                "source": "crates/harness-cli/src/endpoint.rs, coding_prompt and agent_config",
            },
            "permissions": {
                "mode": "--yolo suppresses interactive approvals in the isolated task container. Circuit breakers remain enabled.",
                "source": "crates/harness-cli/src/main.rs, PermissionMode::Bypass",
            },
            "loop": {
                "limits": "Tool loop guard nudges after three identical results and stops after six within a recent window. No added session token budget.",
                "source": "crates/harness-agent/src/loopguard.rs and crates/harness-cli/src/endpoint.rs",
            },
        },
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("output", type=Path, help="Local staging root")
    args = parser.parse_args()
    manifest = build(args.archive)
    folder = args.output / "community" / manifest["id"]
    folder.mkdir(parents=True, exist_ok=False)
    shutil.copyfile(ROOT / "app/src-tauri/icons/128x128.png", folder / "logo.png")
    (folder / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(folder)
