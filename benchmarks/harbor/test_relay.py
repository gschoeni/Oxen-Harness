import asyncio
import base64
import unittest
from types import SimpleNamespace
from unittest.mock import AsyncMock, MagicMock

import httpx

from relay import pump


class RelayTests(unittest.IsolatedAsyncioTestCase):
    async def test_only_configured_route_and_credential_reach_meter(self):
        def meter(request):
            self.assertEqual(
                str(request.url), "http://127.0.0.1:8000/test/v1/chat/completions"
            )
            self.assertEqual(request.headers["authorization"], "Bearer disposable")
            self.assertEqual(request.content, b"{}")
            return httpx.Response(200, content=b"data: [DONE]\n\n")

        stream = asyncio.StreamReader()
        stream.feed_data(base64.b64encode(b"{}") + b"\n")
        stream.feed_eof()
        writer = MagicMock()
        writer.drain = AsyncMock()
        async with httpx.AsyncClient(transport=httpx.MockTransport(meter)) as client:
            await pump(
                SimpleNamespace(stdout=stream, stdin=writer),
                client,
                "http://127.0.0.1:8000/test/v1",
                "disposable",
            )
        out = b"".join(c.args[0] for c in writer.write.call_args_list)
        self.assertEqual(
            out, b"200\n" + base64.b64encode(b"data: [DONE]\n\n") + b"\n\n"
        )

    async def test_only_numeric_retry_delay_crosses_offline_transport(self):
        stream = asyncio.StreamReader()
        stream.feed_data(b"e30=\ne30=\n")
        stream.feed_eof()
        writer = MagicMock()
        writer.drain = AsyncMock()
        values = iter(["18", "hidden"])

        def meter(request):
            return httpx.Response(
                503, headers={"retry-after": next(values), "private": "secret"}
            )

        async with httpx.AsyncClient(transport=httpx.MockTransport(meter)) as client:
            await pump(
                SimpleNamespace(stdout=stream, stdin=writer),
                client,
                "http://localhost/v1",
                "disposable",
            )
        self.assertEqual(
            b"".join(c.args[0] for c in writer.write.call_args_list),
            b"503 18\n\n503\n\n",
        )
