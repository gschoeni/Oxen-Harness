"""Short-lived, host-only chat for one running suite trial."""

import json
import logging
import os
import tempfile
from pathlib import Path
from time import monotonic, time

logger = logging.getLogger(__name__)
MAX_BYTES = 8 * 1024 * 1024
PREVIEW = 8192


def clipped(text):
    return text if len(text) <= PREVIEW else text[:PREVIEW] + "\n… (preview)"


class LiveTrial:
    """One writer per active job. Neither filenames nor instructions come from the guest."""

    def __init__(
        self,
        jobs: Path,
        report: str,
        task: str,
        attempt: int,
        folder: Path,
        *,
        token: str = "",
    ):
        self.path = jobs / f".{report}.{task}.live"
        self.token = token
        self.stream = None
        self.calls = {}
        self.awaiting = set()
        self.buffer = []
        self.last_flush = None
        try:
            prompt = (folder / "instruction.md").read_text(encoding="utf8")
            # A new inode keeps an open reader on its original attempt.
            self.stream = tempfile.NamedTemporaryFile(dir=jobs, delete=False)  # noqa: SIM115 - owned until the worker exits
            self._write(
                "task", text=prompt[:65536], attempt=attempt, started=int(time() * 1000)
            )
            if self.stream:
                os.replace(self.stream.name, self.path)
        except (OSError, UnicodeError) as error:
            self._disable(error)

    def close(self):
        if not self.stream:
            return
        stream, self.stream = self.stream, None
        try:
            stream.close()
        except OSError as error:
            logger.warning("Closing live preview failed (%s)", type(error).__name__)
        for path in (Path(stream.name), self.path):
            try:
                path.unlink(missing_ok=True)
            except OSError as error:
                logger.warning(
                    "Removing live preview failed (%s)", type(error).__name__
                )

    def _disable(self, error):
        logger.warning("Live preview unavailable (%s)", type(error).__name__)
        self.close()

    def _write(self, kind, **fields):
        stream = self.stream
        if not stream or stream.closed:
            return
        try:
            data = (
                json.dumps({"type": kind, **fields}, ensure_ascii=False) + "\n"
            ).encode("utf8", "replace")
            if self.token:
                data = data.replace(self.token.encode(), b"[redacted]")
            limit = b'{"type":"limit"}\n'
            if stream.tell() + len(data) + len(limit) > MAX_BYTES:
                stream.write(limit)
                stream.close()
                return
            stream.write(data)
            stream.flush()
        except (OSError, ValueError) as error:
            self._disable(error)

    def begin(self, body):
        if not self.stream or self.stream.closed:
            return
        # Only outputs of calls we actually showed. Never copy the request,
        # model context, hidden reasoning, headers or tool definitions.
        messages = body.get("messages")
        if isinstance(messages, list):
            results = []
            for msg in reversed(messages):
                if not self.awaiting:
                    break
                if not isinstance(msg, dict) or msg.get("role") != "tool":
                    continue
                key, content = msg.get("tool_call_id"), msg.get("content")
                if (
                    isinstance(key, str)
                    and key in self.awaiting
                    and isinstance(content, str)
                ):
                    results.append((key, clipped(content)))
                    self.awaiting.remove(key)
            for key, text in reversed(results):
                self._write("result", id=key, text=text)
        self.awaiting.clear()
        self.calls.clear()
        self.last_flush = None
        self._write("turn")

    def _flush(self, *, final=False):
        if self.buffer:
            text = "".join(self.buffer)
            self.buffer.clear()
            if self.token:
                text = text.replace(self.token, "[redacted]")
                # A shell command can echo the temporary guest credential.
                # Keep a possible split token out of already published text.
                if not final:
                    for n in range(min(len(text), len(self.token) - 1), 0, -1):
                        if text.endswith(self.token[:n]):
                            self.buffer.append(text[-n:])
                            text = text[:-n]
                            break
            if text:
                self._write("text", text=text)
            self.last_flush = monotonic()

    def delta(self, delta):
        if not self.stream or self.stream.closed or not isinstance(delta, dict):
            return
        text = delta.get("content")
        if isinstance(text, str) and text:
            self.buffer.append(text)
            if self.last_flush is None or monotonic() - self.last_flush >= 0.08:
                self._flush()
        calls = delta.get("tool_calls")
        if not isinstance(calls, list):
            return
        for part in calls:
            if not isinstance(part, dict):
                continue
            index, fn = part.get("index", 0), part.get("function")
            if (
                type(index) is not int
                or not 0 <= index < 64
                or not isinstance(fn, dict)
            ):
                continue
            call = self.calls.setdefault(index, {"id": "", "name": "", "args": ""})
            for key, value in (
                ("id", part.get("id")),
                ("name", fn.get("name")),
                ("args", fn.get("arguments")),
            ):
                if isinstance(value, str) and len(call[key]) <= PREVIEW:
                    call[key] = clipped(call[key] + value)

    def end(self, status=200):
        if not self.stream or self.stream.closed:
            return
        self._flush(final=True)
        if status == 200:
            for index in sorted(self.calls):
                call = self.calls[index]
                self.awaiting.add(call["id"])
                self._write("call", **call)
        self._write("end", status=status)
