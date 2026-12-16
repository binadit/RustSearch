# Check search availability during bulk ingestion

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Run this bounded check with Node.js 22.13 or newer and a trusted local CLI.

```sh
node benchmarks/ingest-reads.mjs target/debug/rustsearch
```

The [probe](../benchmarks/ingest-reads.mjs) starts a temporary authenticated
CLI on loopback with a 60-second lifetime limit. A writer creates one seed
record, then submits ten batches of 256 new IDs to the same index. For each
batch two read-only streams each issue four sequential text searches.
Every response must show a complete old or new count and the corresponding
highest ranked document. Counts cannot regress within a stream. The probe
checks all item acknowledgements, searches after every batch and requires a
final count of 2,561. No request is retried.

The summary reports 80 searches and the number completed before the client
finished reading and decoding the corresponding bulk response. Zero such
completions fails the check. This measures client-visible overlap. It cannot
establish simultaneous execution inside the engine or scheduler priority.
Nearest-rank p50, p95 and p99 in milliseconds include HTTP, parsing and
response validation for those 80 searches only. With 80 samples p99 is the
maximum. The preliminary and post-batch checks are excluded. These local
observations provide no latency guarantee or estimate of production capacity.
