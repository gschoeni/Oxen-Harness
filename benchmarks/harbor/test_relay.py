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
