# RS-04 · Compare local RustSearch and OpenSearch responses

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Run [compare.mjs](../benchmarks/compare.mjs) with Node.js 22.13 or later. It has no package dependencies. Use disposable, unauthenticated, single-node servers on IPv4 loopback. The reference for the initial run was OpenSearch 3.9.0. Use a fresh RustSearch data directory.

```sh
node benchmarks/compare.mjs --self-test
node benchmarks/compare.mjs 19264 19263
```

Pass the RustSearch port first, followed by the OpenSearch port. An optional third argument names a **new directory** under an existing parent. Without it the script prints a new temporary directory. Copy evidence you want to retain before the operating system cleans its temporary files. Review server and cluster metadata before sharing it.

The runner checks both server identities before sending writes. It uses the same random index name on both servers and fixed IDs. It sends one request at a time with a 15-second timeout and no redirects. Both servers use their default index settings and the same explicit mappings. Writes that require immediate visibility request `refresh=true`. After each run it deletes only a test index whose creation returned HTTP 200. If a timeout or interrupted process prevents cleanup, check the exact name in the manifest on the disposable instances. Never use a wildcard for cleanup.

## What the evidence contains

| File | Contents |
| --- | --- |
| `manifest.json` | SHA-256 of the script, Node version, times, ports, random index name, raw server identity, each server's index metadata and cleanup response. OpenSearch also reports plugin names and versions. RustSearch's index endpoint exposes mappings only. |
| `fixtures.json` | Ordered steps with method, path relative to the generated index, content type, exact request body including NDJSON newlines, comparison kind and fixed expectation. |
| `rustsearch.json`, `opensearch.json` | Per step, the HTTP status, content type and original UTF-8 response body in `text`. |
| `normalized.json` | The independent expected status and value next to each engine's observed status and value. |
| `differences.json` | Totals, expectation failures, and status and JSON body differences between engines. For engine comparisons, left is RustSearch and right is OpenSearch. For failures, left is the expectation. Paths use JSON Pointer escaping. A missing subtree counts once and appears as `{"absent":true}`. |

The 20 cases exercise strict mapping creation and inspection, missing documents, create conflicts and readback, replacement that removes a field, partial update, bulk validation, retry, multi-get with repeated IDs, ascending and descending numeric sorting, filtering on an optional keyword, deletion, repeated deletion and the remaining count.

A workflow check compares HTTP status and the fields named by its fixture kind. Reads compare exact source objects including absent fields. Writes compare ID and result. Conflicts compare the error type. Bulk checks the error flag, operation, ID, status and result or error type for every item in order. Searches compare total, relation, ordered IDs and complete sources. Mapping, acknowledgement and count checks use the corresponding returned value. Both servers are judged against the fixture, so identical wrong answers fail.

The separate JSON comparison skips only numeric top-level `took` when both responses include it. It keeps missing fields, nulls, error reasons, scores, shard metadata, sequence numbers and array order. It compares parsed values, so whitespace, object key order and equivalent numeric representations such as `1` and `1.0` do not count as differences. The original response text remains available. HTTP headers and discovery metadata are outside this comparison.

A failed expectation, transport error or failed cleanup causes a nonzero exit. Extra response differences stay visible even when the workflow passes. Check for `finished` in the manifest before using a run as evidence.

## Run every probe against a reference

`bash benchmarks/reference.sh target/debug/rustsearch OPENSEARCH_PORT` starts a fresh RustSearch server and runs every two-port probe of `check.sh` against it and the reference. It skips the three vector probes that test RustSearch extensions on one port. Use a disposable reference without other indexes: an index with an unassigned replica changes global shard totals. On 24 December 2026 all 70 probes passed against main and the official OpenSearch 3.9.0 container image (`opensearchproject/opensearch:3.9.0`, arm64, security plugin disabled, loopback only).

## Initial run and limits

RustSearch `0.2.0-beta.1+main` and OpenSearch `3.9.0` passed all 40 workflow checks. Before conditional writes, the full comparison reported 97 differences across 15 of the 20 cases. Repeating the run with revision tokens yielded 92 differences and zero workflow failures. Adding per-document versions and local shard metadata reduced this to 78 differences with all 40 checks still passing. For example, numeric sorting returned the same ordered IDs, while RustSearch returned a score of zero and omitted the per-hit sort array. OpenSearch returned a null score and included sort values. Counts may change as versions or defaults change.

This probe uses distinct numeric sort keys present in every indexed document. It does not cover ties, missing sort keys, scoring equivalence, concurrent clients, authorization, performance, restart recovery or distributed behavior. A passing run establishes only the tested workflow subset.
