"""Stream one Oxen RPC prompt with just Python 3.10+. Deny unattended approvals."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys


def run(prompt, cwd, resume=None):
    binary = os.environ.get("OXEN_HARNESS_BIN", "oxen-harness")
    with subprocess.Popen(
        [binary, "rpc"], stdin=subprocess.PIPE, stdout=subprocess.PIPE
    ) as agent:
        sequence = 0

        def send(command, **params):
            nonlocal sequence
            sequence += 1
            request = {"id": sequence, "type": command, **params}
            agent.stdin.write(json.dumps(request).encode() + b"\n")
            agent.stdin.flush()
            return sequence

        def receive():
            line = agent.stdout.readline()
            if not line:
                raise RuntimeError("Oxen exited before the request finished")
            msg = json.loads(line)
            if msg["type"] == "response" and not msg["success"]:
                raise RuntimeError(msg["error"])
            return msg

        def request(command, **params):
            expected = send(command, **params)
            while True:
                msg = receive()
                if msg.get("id") == expected:
                    return msg["data"]

        try:
            request("initialize")
            root = str(Path(cwd).resolve())
            if resume:
                info = request("resume_session", session=resume, cwd=root)
            else:
                info = request("new_session", cwd=root)
            sid = info["session_id"]
            print(f"Session {sid}", file=sys.stderr)
            run_id = request("prompt", session=sid, prompt=prompt)["run"]
            streamed = False
            while True:
                msg = receive()
                if msg.get("session") != sid or msg.get("run") != run_id:
                    continue
                if msg["type"] == "run.settled":
                    if msg["stopReason"] != "end_turn":
                        raise RuntimeError(msg["error"] or msg["stopReason"])
                    if not streamed:
                        print(msg["text"], end="")
                    print()
                    return sid
                event = msg["event"]
                if event["type"] == "agent.token":
                    streamed = True
                    print(event["token"], end="", flush=True)
                elif event["type"] == "agent.approval_request":
                    print(f"Denied {event['tool']}", file=sys.stderr)
                    send("answer_approval", session=sid, run=run_id,
                         request=event["id"], decision="deny")
                elif event["type"] == "agent.question":
                    send("answer_question", session=sid, run=run_id,
                         request=event["id"], answers=[])
        finally:
            agent.stdin.close()
            try:
                agent.wait(timeout=5)
            except subprocess.TimeoutExpired:
                agent.kill()
                agent.wait()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("prompt")
    parser.add_argument("--cwd", default=".")
    parser.add_argument("--resume")
    args = parser.parse_args()
    run(args.prompt, args.cwd, args.resume)
