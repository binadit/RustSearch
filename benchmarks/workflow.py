"""Replay a small catalog migration with an official opensearch-py client."""

import argparse
from contextlib import contextmanager, ExitStack
from importlib.metadata import version
import json
from pathlib import Path
import re
import secrets
from selectors import DefaultSelector, EVENT_READ
import subprocess
import time
from tempfile import TemporaryDirectory
from unittest import TestCase
from uuid import uuid4

from opensearchpy.exceptions import ConflictError

from client import client

check = TestCase()
BLUE = {"a": {"price": 99}}
GREEN = {"a": {"price": 110}, "b": {"price": 120}, "c": {"price": 130}}


@contextmanager
def local(binary, root, token):
    command = [binary, "--auth-file", root / "auth", "--data", root / "data",
               "--bind", "127.0.0.1:0"]
    with subprocess.Popen(command, stdout=subprocess.PIPE, text=True) as server:
        try:
            with DefaultSelector() as selector:
                selector.register(server.stdout, EVENT_READ)
                if not selector.select(timeout=10):
                    raise TimeoutError("RustSearch startup timed out")
            address = re.fullmatch(r"RustSearch listening on http://127\.0\.0\.1:(\d+)",
                                   server.stdout.readline().strip())
            if not address:
                raise RuntimeError("Expected ephemeral loopback listener")
            with client(int(address[1]), token) as api:
                yield api
        finally:
            server.terminate()
            try:
                server.wait(timeout=5)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait()
                raise


@contextmanager
def reference(binary, root, name):
    ports = root / 'logs/http.ports'
    ports.unlink(missing_ok=True)
    command = [binary, '-Ediscovery.type=single-node', '-Enetwork.host=127.0.0.1',
               '-Ehttp.port=0', '-Etransport.port=0', '-Enode.portsfile=true',
               f'-Epath.data={root}/data', f'-Epath.logs={root}/logs', f'-Ecluster.name={name}']
    with subprocess.Popen(command, stdout=subprocess.DEVNULL) as process:
        try:
            deadline = time.monotonic() + 90
            while process.poll() is None and time.monotonic() < deadline:
                if ports.is_file():
                    lines = ports.read_text().splitlines()
                    if lines:
                        host, _, port = lines[0].rpartition(':')
                        if host != '127.0.0.1' or not port.isdecimal():
                            raise RuntimeError('Expected a loopback port')
                        with client(int(port)) as api:
                            if api.info()['cluster_name'] != name:
                                raise RuntimeError('Unexpected cluster identity')
                            if api.cluster.health(wait_for_status='yellow')['timed_out']:
                                raise TimeoutError('Cluster recovery timed out')
                            yield api
                            return
                time.sleep(0.2)
            raise RuntimeError('No private OpenSearch listener')
        finally:
            process.terminate()
            try:
                process.wait(timeout=30)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
                raise


def change(api, alias, previous, target):
    actions = []
    if previous:
        actions.append({"remove": {"index": previous, "alias": alias}})
    if target:
        actions.append({"add": {"index": target, "alias": alias}})
    result = api.indices.update_aliases(body={"actions": actions})
    check.assertTrue(result["acknowledged"])


def verify(api, alias, index, expected):
    check.assertEqual(api.indices.get_alias(name=alias), {index: {"aliases": {alias: {}}}})
    hits = api.search(index=alias, body={"query": {"match_all": {}}})["hits"]
    check.assertEqual(hits["total"]["value"], len(expected))
    check.assertEqual({doc["_index"] for doc in hits["hits"]}, {index})
    check.assertEqual({doc["_id"]: doc["_source"] for doc in hits["hits"]}, expected)
    for key, source in expected.items():
        doc = api.get(index=alias, id=key)
        check.assertEqual(doc["_source"], source)
        check.assertEqual(doc["_version"], 2 if expected == GREEN and key == "a" else 1)


def migrate(api, index, report):
    api.create(index=index, id="a", body={"price": 100}, refresh=True)
    original = api.get(index=index, id="a")
    stale = {"if_seq_no": original["_seq_no"],
             "if_primary_term": original["_primary_term"]}
    updated = api.update(index=index, id="a", body={"doc": GREEN["a"]},
                         params={**stale, "refresh": "true"})
    check.assertEqual(updated["_version"], 2)
    with check.assertRaises(ConflictError) as conflict:
        api.update(index=index, id="a", body={"doc": {"price": 0}}, params=stale)
    report["update_conflict"] = conflict.exception.status_code
    check.assertEqual(report["update_conflict"], 409)
    check.assertEqual(api.get(index=index, id="a")["_source"], GREEN["a"])
    with check.assertRaises(ConflictError) as duplicate:
        api.create(index=index, id="a", body={"price": 0})
    report["duplicate"] = duplicate.exception.status_code
    check.assertEqual(report["duplicate"], 409)
    batch = api.bulk(index=index, refresh=True, body=[
        {"create": {"_id": "a"}}, {"price": 0},
        {"create": {"_id": "b"}}, GREEN["b"],
        {"create": {"_id": "c"}}, {"price": "invalid"},
    ])
    check.assertTrue(batch["errors"])
    items = [item["create"] for item in batch["items"]]
    report["bulk"] = [[item["_id"], item["status"]] for item in items]
    check.assertEqual(report["bulk"], [["a", 409], ["b", 201], ["c", 400]])
    check.assertFalse(api.exists(index=index, id="c"))
    # Repair invalid input only. Never replay a duplicate or an acknowledged item.
    retry = []
    for item in items:
        if item["status"] == 400:
            key = item["_id"]
            retry.extend([{"create": {"_id": key}}, GREEN[key]])
    repaired = api.bulk(index=index, refresh=True, body=retry)
    check.assertFalse(repaired["errors"])
    report["retry"] = [[item["create"]["_id"], item["create"]["status"]]
                       for item in repaired["items"]]
    check.assertEqual(report["retry"], [["c", 201]])


def replay(connect, restart, reference_server=False):
    run = "workflow-" + uuid4().hex
    blue, green, alias = (run + suffix for suffix in ("-blue", "-green", "-live"))
    created = []
    current = None
    with ExitStack() as stack:
        api = stack.enter_context(connect())
        info = api.info()
        if not reference_server:
            check.assertEqual(info["name"], "RustSearch")
        else:
            check.assertEqual(info["version"]["distribution"], "opensearch")
        report = {"run": run, "client": version("opensearch-py"),
                  "server": info["version"]["number"], "restart": "skipped"}
        check.assertFalse(api.indices.exists_alias(name=alias))
        try:
            for index in (blue, green):
                api.indices.create(index=index, body={"mappings": {"properties": {
                    "price": {"type": "long"},
                }}})
                created.append(index)
            api.create(index=blue, id="a", body=BLUE["a"], refresh=True)
            change(api, alias, None, blue)
            current = blue
            verify(api, alias, blue, BLUE)
            migrate(api, green, report)
            verify(api, alias, blue, BLUE)
            change(api, alias, blue, green)
            current = green
            verify(api, alias, green, GREEN)
            report["switched"] = sorted(GREEN)
            if restart:
                # Closed clients must never reconnect to a recycled ephemeral port.
                api = None
                stack.close()
                api = stack.enter_context(connect())
                verify(api, alias, green, GREEN)
                report["restart"] = "passed"
            change(api, alias, green, blue)
            current = blue
            verify(api, alias, blue, BLUE)
            report["rollback"] = sorted(BLUE)
        finally:
            if api is not None:
                with ExitStack() as cleanup:
                    for index in created:
                        cleanup.callback(api.indices.delete, index=index)
                    if current:
                        change(api, alias, current, None)
        check.assertFalse(api.indices.exists_alias(name=alias))
        for index in created:
            check.assertFalse(api.indices.exists(index=index))
        report["cleanup"] = "passed"
        print(json.dumps(report), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("reference_port", type=int, nargs="?")
    parser.add_argument("--reference-binary", type=Path,
                        help="Start and restart a disposable local OpenSearch distribution")
    args = parser.parse_args()
    if args.reference_port is not None and args.reference_binary:
        parser.error("Choose an existing port or a private reference binary")
    if args.reference_port is not None and not 1 <= args.reference_port <= 65535:
        parser.error("Reference port must be in the range 1 to 65535")
    check.assertEqual(version("opensearch-py"), "3.2.0")
    binary = args.binary.resolve(strict=True)
    with TemporaryDirectory(prefix="rustsearch-workflow-") as directory:
        root = Path(directory)
        token = secrets.token_hex(32)
        auth = root / "auth"
        auth.touch(mode=0o600)
        auth.write_text(f"{token} admin\n", encoding="ascii")
        replay(lambda: local(binary, root, token), restart=True)
    if args.reference_port:
        replay(lambda: client(args.reference_port), restart=False, reference_server=True)
    if args.reference_binary:
        executable = args.reference_binary.resolve(strict=True)
        name = "replay-" + uuid4().hex
        with TemporaryDirectory(prefix="opensearch-workflow-") as directory:
            root = Path(directory)
            replay(lambda: reference(executable, root, name), restart=True, reference_server=True)


if __name__ == "__main__":
    main()
