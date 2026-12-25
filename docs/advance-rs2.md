# Bring a restored copy forward to a later snapshot (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

A full restore rebuilds every index from one snapshot. When a copy of an earlier snapshot is already running, [tools/advance-rs2.mjs](../tools/advance-rs2.mjs) writes only the documents that differ in a later one. Use Node.js 22.13 or newer on Linux or macOS, on the same machine as the target.

```sh
node tools/backup-rs2.mjs restore store "$EARLIER" earlier.rsnap
node tools/backup-rs2.mjs restore store "$LATER" later.rsnap
node tools/advance-rs2.mjs earlier.rsnap later.rsnap 9200
node tools/advance-rs2.mjs earlier.rsnap later.rsnap 9200 --apply
```

The files are complete rs2 snapshots, for example from the [incremental store](backup-rs2.md). The target listens on 127.0.0.1 over plain HTTP. It is a standalone server that was [restored](replication.md#restore-to-a-new-primary) from the earlier snapshot, or the leader of a [local write group](cluster.md) that holds the same documents and versions. Give an admin token through `RUSTSEARCH_TOKEN` when the target uses an auth file. Stop all other writes to the target.

Without `--apply` nothing is written. The report says what would happen:

```json
{"applied":false,"indexes":3,"indexes_created":1,"indexes_widened":1,"written":82,"deleted":25,"already":0,"unchanged":2934}
```

`already` counts differences that the target has. With `--apply` the report also has `verified`, the number of documents compared afterwards.

## What it does

1. It checks the structure and checksum of both files and compares every document by content and version.
2. It reads every document that must change from the target. Each one must be as in the earlier snapshot, or already as in the later one. The number of documents and the fields must fit too. Otherwise it stops before the first write.
3. It creates new indexes and [adds new fields](put-mapping.md). Then it writes the differences in bulk requests with the version of the later snapshot as an [external version](versions.md), so a newer document on the target is never overwritten.
4. It compares the fields, the number of documents and every document of all indexes in the snapshot with the target, including versions. Numbers are compared as written, without rounding.

| Exit | Meaning |
| --- | --- |
| 0 | The plan is complete, or with `--apply` the target equals the later snapshot. |
| 1 | Nothing was written by this run. The message says why. |
| 2 | A part may be written. Find the cause and run the same command again. It continues with what is missing. |

Messages contain no index names, document IDs, content or tokens.

## When to use a full restore instead

- An index is gone in the later snapshot. The tool never removes an index.
- An index was deleted and created again, or a field changed type.
- A version went down or stayed equal while the content changed.
- One document is larger than 7 MiB or a snapshot larger than 256 MiB.
- The target is a write group and the later snapshot has new fields in an existing index. A group [refuses mapping changes](cluster.md).

## Limits

- A document that was deleted gets the deletion version from the snapshot. The history of a deletion lasts 60 seconds, so when it is missing the tool uses the last known version plus one.
- Revision tokens (`_seq_no` and `_primary_term`) are new, as after a full restore. Aliases, templates, pipelines and grants are not part of a snapshot.
- Extra indexes on the target are neither changed nor reported.
- Both snapshots are held in memory. Reading and checking still costs time in proportion to the whole snapshot. Only the writes are proportional to the differences.
- Readers of the target see the changes arrive in parts. Direct traffic to it after exit 0.

## Evidence

`node benchmarks/advance-rs2.mjs target/debug/rustsearch` publishes two real snapshots of a server with a token. Between them 82 documents are written and 25 deleted, with a new index, new fields, a vector, a nested field, the largest and smallest 64-bit integers, a version above 2^53 and IDs with spaces, slashes, quotes and non-ASCII letters. It restores the first one, applies a part by hand as an interrupted run would, and lets the tool finish. Afterwards the text of all documents, their versions and the mappings equal those of the origin, also after a restart, and a repeat writes nothing. Refusals cover damaged and truncated files, exchanged files, a changed type, a lower version, a wrong token, a foreign write and an extra document, each before the first write.

`node benchmarks/cluster-restore.mjs target/debug/rustsearch` does the same on a [group of three members](restore-drill.md#restore-onto-an-empty-local-write-group-main-only) with 91 differences and compares every member. On a busy laptop on 25 December 2026 that took 1.4 s, against 6.1 s for copying all 1,798 documents. These are functional tests on small data, not a capacity measurement.

Of eleven deliberate defects in the tool the probe catches ten. An unchecked item status in a bulk answer passes, because the final comparison finds the same problem.
