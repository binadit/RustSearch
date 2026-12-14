"""Reproduce two transport failures on a private CLI using official Python clients."""

import argparse
import asyncio
from contextlib import suppress
from importlib.metadata import version
from pathlib import Path
from unittest import TestCase
from uuid import uuid4

from opensearchpy import AsyncOpenSearch, OpenSearch
from opensearchpy.exceptions import ConnectionTimeout, RequestError

from client import client, local_server

check = TestCase()
HOST = "127.0.0.1"


async def interrupt(port, token, index, *, cancel):
    """Stop one upload before completion or withhold the committed response."""
    doc_id = "partial" if cancel else "committed"
    path = f"/{index}/_doc/{doc_id}"
    incoming = asyncio.get_running_loop().create_future()

    def accept(reader, writer):
        if incoming.done():
            writer.close()
        else:
            incoming.set_result((reader, writer))

    async with await asyncio.start_server(accept, HOST, 0) as relay:
        relay_port = relay.sockets[0].getsockname()[1]
        async with AsyncOpenSearch(
            hosts=[{"host": HOST, "port": relay_port}],
            timeout=10 if cancel else 1,
            max_retries=0,
            retry_on_timeout=False,
        ) as api:
            task = asyncio.create_task(api.index(
                index=index, id=doc_id, body={"subject": doc_id}
            ))
            peer = upstream = None
            try:
                await asyncio.wait((incoming, task), return_when=asyncio.FIRST_COMPLETED)
                if task.done():
                    await task
                    raise AssertionError("request completed before relay accepted it")
                reader, peer = incoming.result()
                relay.close()
                # Only this single fixed document path is accepted. No forwarding
                # of arbitrary URLs, headers, tokens or user-provided documents.
                request = await reader.readuntil(b"\r\n\r\n")
                line, *headers = request.decode("ascii").split("\r\n")
                check.assertEqual(line, f"PUT {path} HTTP/1.1")
                lengths = [h.split(":", 1)[1] for h in headers
                           if h.lower().startswith("content-length:")]
                check.assertEqual(len(lengths), 1)
                length = int(lengths[0])
                check.assertTrue(1 < length <= 1024)
                body = await reader.readexactly(length)

                response, upstream = await asyncio.open_connection(HOST, port)
                upstream.write((
                    f"PUT {path} HTTP/1.1\r\nHost: {HOST}:{port}\r\n"
                    f"Authorization: Bearer {token}\r\nContent-Type: application/json\r\n"
                    f"Content-Length: {length}\r\nConnection: close\r\n\r\n"
                ).encode("ascii"))
                upstream.write(body[:-1] if cancel else body)
                await upstream.drain()
                if cancel:
                    check.assertTrue(task.cancel())
                    with check.assertRaises(asyncio.CancelledError):
                        await task
                else:
                    # Wait for the real server to acknowledge, but never pass that
                    # reply to the client. A timeout does not imply a failed write.
                    check.assertIn(b" 201 ", await response.readline())
                    check.assertFalse(task.done(), "server did not commit within one second")
                    with check.assertRaises(ConnectionTimeout):
                        await task
                check.assertEqual(await reader.read(1), b"", "client did not disconnect")
            finally:
                for writer in (upstream, peer):
                    if writer:
                        writer.close()
                        await writer.wait_closed()
                if not task.done():
                    task.cancel()
                    with suppress(asyncio.CancelledError):
                        await task


async def run(binary):
    index = "transport-" + uuid4().hex
    with local_server(binary, index) as (port, admin, _), client(port, admin) as api:
        api.index(index=index, id="first", body={"subject": "first"})
        with OpenSearch(
            hosts=[{"host": HOST, "port": port}],
            headers={"Authorization": "Bearer " + admin},
            http_compress=True,
            max_retries=0,
        ) as compressed:
            with check.assertRaises(RequestError) as gzip_error:
                compressed.index(index=index, id="gzip", body={"subject": "compressed"})
            check.assertEqual(gzip_error.exception.status_code, 400)
            check.assertEqual(gzip_error.exception.error, "illegal_argument_exception")
            check.assertEqual(gzip_error.exception.info["error"]["reason"], "malformed JSON")
        check.assertFalse(api.exists(index=index, id="gzip"))
        print("Gzip write rejected with HTTP 400, document absent")

        with check.assertRaises(RequestError) as invalid:
            api.search(index=index, body={"query": {"unsupported": {}}})
        check.assertEqual(invalid.exception.status_code, 400)
        check.assertEqual(invalid.exception.error, "illegal_argument_exception")
        results = api.msearch(index=index, body=[
            {}, {"query": {"match_all": {}}},
            {}, {"sort": [{"unknown": "asc"}]},
        ])["responses"]
        check.assertEqual([item["status"] for item in results], [200, 400])
        check.assertEqual(results[1]["error"]["type"], "illegal_argument_exception")
        print("Invalid query and mixed multi-search errors verified")

        await asyncio.wait_for(interrupt(port, admin, index, cancel=True), timeout=15)
        check.assertFalse(api.exists(index=index, id="partial"))
        check.assertEqual(api.count(index=index)["count"], 1)
        print("Cancelled client task closed its connection, incomplete upload absent")

        await asyncio.wait_for(interrupt(port, admin, index, cancel=False), timeout=15)
        check.assertEqual(api.get_source(index=index, id="committed"), {"subject": "committed"})
        check.assertEqual(api.count(index=index)["count"], 2)
        print("Client timed out after HTTP 201, committed write still readable")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="Local RustSearch CLI executable")
    args = parser.parse_args()
    print("opensearch-py", version("opensearch-py"), "aiohttp", version("aiohttp"))
    asyncio.run(run(args.binary.resolve(strict=True)))
