# Check two migration exports

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use two complete [v1 exports](export.md) from the same authorized scope.
Keep both files in a private local directory. With Node.js 24 or newer
on Unix, run the following command from the repository root.

```sh
node tools/compare-exports.mjs before.ndjson after.ndjson
```

| Exit | Meaning |
| --- | --- |
| 0 | All IDs and serialized sources match. |
| 1 | At least one export could not be verified. No counts are printed. |
| 2 | Both exports passed verification and differences were found. |

For example, one document was updated, one disappeared and two arrived.

```json
{"unchanged":23,"changed":1,"removed":1,"added":2}
```

The left count is unchanged + changed + removed. The right count is
unchanged + changed + added. Only counts are emitted. The command merges
the two sorted files in one pass, checking record hashes, order, manifest
hashes, counts, UTF-8, line limits and file sizes. It rejects final-path
symlinks. Keep the files immutable during the check.

A change in field order or number spelling can change the hash. An absent
ID can reflect a deletion, a change in permissions or a different index.
Investigate differences against the authoritative change log before taking
action. This tool cannot authenticate an export, detect transient changes
between snapshots, verify permissions or prove that the target indexed
the records. Never delete records based on the counts alone.
