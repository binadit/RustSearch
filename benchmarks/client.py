"""Run official opensearch-py probes on a disposable RustSearch CLI and local peers."""

import argparse
from contextlib import closing, contextmanager
from importlib.metadata import version
from pathlib import Path
import re
import secrets
from selectors import DefaultSelector, EVENT_READ
import subprocess
from tempfile import TemporaryDirectory
from unittest import TestCase
from uuid import uuid4

from opensearchpy import OpenSearch
from opensearchpy.exceptions import (
    AuthenticationException,
    AuthorizationException,
    ConflictError,
    NotFoundError,
)

check = TestCase()


def client(port, token=None):
    return closing(OpenSearch(
        hosts=[{"host": "127.0.0.1", "port": port}],
        headers={"Authorization": f"Bearer {token}"} if token else {},
        timeout=10,
        max_retries=0,
        retry_on_timeout=False,
    ))


@contextmanager
def local_server(binary, index):
    with TemporaryDirectory(prefix="rustsearch-python-") as directory:
        root = Path(directory)
        auth = root / "auth"
        admin, reader = secrets.token_hex(32), secrets.token_hex(32)
        auth.touch(mode=0o600)
        auth.write_text(f"{admin} admin\n{reader} read:{index}\n", encoding="ascii")
        command = [binary, "--auth-file", auth, "--data", root / "data",
                   "--bind", "127.0.0.1:0"]
        with subprocess.Popen(command, stdout=subprocess.PIPE, text=True) as server:
            try:
                with DefaultSelector() as selector:
                    selector.register(server.stdout, EVENT_READ)
                    if not selector.select(timeout=10):
                        raise TimeoutError("RustSearch startup timed out")
                line = server.stdout.readline().strip()
                address = re.fullmatch(r"RustSearch listening on http://127\.0\.0\.1:(\d+)", line)
                if not address:
                    raise RuntimeError("Expected a loopback listener on an ephemeral port")
                yield int(address[1]), admin, reader
            finally:
                server.terminate()
                try:
                    server.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    server.kill()
                    server.wait()


def probe(api, index):
    check.assertTrue(api.indices.exists(index=index))
    check.assertFalse(api.exists(index=index, id="absent"))
    with check.assertRaises(NotFoundError) as missing:
        api.get(index=index, id="absent")
    check.assertEqual(missing.exception.status_code, 404)

    original = {"subject": "Printer offline", "team": "West", "minutes": 15}
    changed = dict(original, minutes=90)
    created = api.create(index=index, id="a", body=original, refresh=True)
    check.assertEqual(created["result"], "created")
    with check.assertRaises(ConflictError) as duplicate:
        api.create(index=index, id="a", body=changed)
    check.assertEqual(duplicate.exception.status_code, 409)
    check.assertEqual(duplicate.exception.error, "version_conflict_engine_exception")
    check.assertEqual(api.get_source(index=index, id="a"), original)

    second = {"subject": "Printer storing", "team": "West", "minutes": 30}
    third = {"subject": "Café", "team": "East", "minutes": 75}
    api.index(index=index, id="b", body=second)
    bulk = api.bulk(index=index, refresh=True, body=[
        {"create": {"_id": "a"}}, changed,
        {"index": {"_id": "c"}}, third,
    ])
    check.assertTrue(bulk["errors"])
    check.assertEqual(bulk["items"][0]["create"]["status"], 409)
    check.assertEqual(bulk["items"][1]["index"]["status"], 201)
    docs = api.mget(index=index, body={"ids": ["c", "absent", "a"]})["docs"]
    check.assertEqual([doc["_id"] for doc in docs], ["c", "absent", "a"])
    check.assertFalse(docs[1]["found"])
    check.assertEqual(docs[0]["_source"], third)
    check.assertEqual(docs[2]["_source"], original)

    query = {"bool": {"must": {"match": {"subject": "printer"}},
                      "filter": {"term": {"team": "West"}}}}
    result = api.search(index=index, body={"query": query, "sort": [{"minutes": "desc"}]})
    check.assertEqual([doc["_id"] for doc in result["hits"]["hits"]], ["b", "a"])
    api.update(index=index, id="b", body={"doc": {"minutes": 45}}, refresh=True)
    check.assertEqual(api.get(index=index, id="b")["_source"], dict(second, minutes=45))
    check.assertEqual(api.count(index=index, body={"query": query})["count"], 2)

    api.indices.refresh(index=index)
    batch = api.msearch(index=index, body=[
        {}, {"query": {"match_phrase": {"subject": "printer offline"}}},
        {}, {"query": query, "size": 0, "aggs": {"times": {"stats": {"field": "minutes"}}}},
    ])["responses"]
    check.assertEqual([item["status"] for item in batch], [200, 200])
    check.assertEqual([hit["_id"] for hit in batch[0]["hits"]["hits"]], ["a"])
    check.assertEqual(batch[1]["aggregations"]["times"],
                      {"count": 2, "min": 15, "max": 45, "sum": 60, "avg": 30})
    api.delete(index=index, id="a", refresh=True)
    check.assertFalse(api.exists(index=index, id="a"))
    check.assertEqual(api.count(index=index)["count"], 2)


def run(port, index, admin=None, reader=None):
    with client(port, admin) as api:
        info = api.info()
        check.assertTrue(api.ping())
        check.assertFalse(api.indices.exists(index=index))
        api.indices.create(index=index, body={"mappings": {"properties": {
            "subject": {"type": "text"}, "team": {"type": "keyword"},
            "minutes": {"type": "long"},
        }}})
        try:
            if reader:
                with client(port) as anonymous, client(port, reader) as scoped:
                    with check.assertRaises(AuthenticationException) as unauthenticated:
                        anonymous.count(index=index)
                    check.assertEqual(unauthenticated.exception.status_code, 401)
                    check.assertEqual(scoped.count(index=index)["count"], 0)
                    with check.assertRaises(AuthorizationException) as forbidden:
                        scoped.index(index=index, id="denied", body={"minutes": 1})
                    check.assertEqual(forbidden.exception.status_code, 403)
            probe(api, index)
        finally:
            api.indices.delete(index=index)
        check.assertFalse(api.indices.exists(index=index))
        print(f"127.0.0.1:{port} server {info['version']['number']} passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="Local RustSearch CLI executable")
    parser.add_argument("ports", type=int, nargs="*", help="Disposable loopback reference ports")
    args = parser.parse_args()
    if any(not 1 <= port <= 65535 for port in args.ports):
        parser.error("Ports must be in the range 1 to 65535")
    print("opensearch-py", version("opensearch-py"))
    index = "python-" + uuid4().hex
    with local_server(args.binary.resolve(strict=True), index) as (port, admin, reader):
        run(port, index, admin, reader)
    for port in args.ports:
        run(port, "python-" + uuid4().hex)


if __name__ == "__main__":
    main()
