"""DeepSWE model transport for Harbor 0.31 Docker tasks with network disabled."""

import asyncio
import base64
import os

import httpx

from meter import retry_seconds
from oxen import Oxen

# Guest requests have no destination or headers. The host fixes both. Use
# Docker's stdio so Harbor can keep the task in its offline network namespace.
GUEST = """
import sys,base64
from http.server import HTTPServer,BaseHTTPRequestHandler
class Handler(BaseHTTPRequestHandler):
    def log_message(self,*args):
        pass
    def do_POST(self):
        size=int(self.headers.get('Content-Length','0'))
        if self.path!='/v1/chat/completions' or not 0<size<=5000000:
            self.send_error(400)
            return
        print(base64.b64encode(self.rfile.read(size)).decode(),flush=True)
        status, _, delay = input().partition(" ")
        self.send_response(int(status))
        if delay:
            self.send_header("Retry-After",str(int(delay)))
        self.send_header('Content-Type','text/event-stream')
        self.end_headers()
        while line:=input():
            self.wfile.write(base64.b64decode(line))
server=HTTPServer(('127.0.0.1',0),Handler)
print(server.server_port,flush=True)
server.serve_forever()
"""


async def pump(process, client, base, token):
    while line := await process.stdout.readline():
        body = base64.b64decode(line.strip(), validate=True)
        async with client.stream(
            "POST",
            base + "/chat/completions",
            content=body,
            headers={
                "Authorization": "Bearer " + token,
                "Content-Type": "application/json",
            },
        ) as response:
            delay = retry_seconds(response.status_code, response.headers)
            hint = "" if delay is None else f" {delay}"
            process.stdin.write(f"{response.status_code}{hint}\n".encode())
            async for block in response.aiter_bytes():
                if block:
                    process.stdin.write(base64.b64encode(block) + b"\n")
                    await process.stdin.drain()
            process.stdin.write(b"\n")
            await process.stdin.drain()


class OfflineOxen(Oxen):
    async def run(self, instruction, environment, context):
        cid = await environment._platform._resolve_service_container("main")
        proc = await asyncio.create_subprocess_exec(
            "docker",
            "exec",
            "-i",
            cid,
            "python3",
            "-u",
            "-c",
            GUEST,
            stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE,
            limit=8 * 1024 * 1024,
        )
        async with httpx.AsyncClient(timeout=205, trust_env=False) as client:
            try:
                port = int(await asyncio.wait_for(proc.stdout.readline(), timeout=30))
                reader = asyncio.create_task(
                    pump(
                        proc,
                        client,
                        os.environ["OXEN_HARBOR_URL"],
                        os.environ["OXEN_HARBOR_KEY"],
                    )
                )
                agent = asyncio.create_task(
                    super().run(instruction, environment, context, local_port=port)
                )
                try:
                    done, _ = await asyncio.wait(
                        {agent, reader}, return_when=asyncio.FIRST_COMPLETED
                    )
                    if reader in done:
                        await reader
                        raise RuntimeError("Docker model relay ended before the agent")
                    await agent
                finally:
                    reader.cancel()
                    agent.cancel()
                    await asyncio.gather(reader, agent, return_exceptions=True)
            finally:
                if proc.returncode is None:
                    proc.terminate()
                await proc.wait()
