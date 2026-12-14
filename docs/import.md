# Resume an NDJSON import on one local RustSearch writer

RustSearch is designed as an alternative to OpenSearch for local full-text search.

[tools/import.mjs](../tools/import.mjs) loads a fixed dataset into a **new disposable index**. Keep the existing index serving traffic. Use Node.js 22.13 or newer with built-in `node:sqlite`. Some Node versions print an experimental SQLite warning.

Use a trusted machine, an immutable local input file and a private working directory. Allow space for both the new RustSearch index and a local SQLite database containing every document ID and the batch boundaries. Give this process exclusive use of the target and checkpoint for the entire job, including interruptions. Do not let other clients write, delete, rename or swap the index. The tool uses plain HTTP only on 127.0.0.1. On an authenticated CLI, inject the admin bearer token through `RUSTSEARCH_TOKEN`. Never pass a token as a command argument.

Use the [CSV converter](csv.md) or a [PostgreSQL](postgresql.md) or [MySQL](mysql.md) export to prepare a fixed NDJSON input.

## Example

With a disposable RustSearch CLI listening on port 19264, run these commands from the repository root. They use a fresh directory, a random index name and synthetic records.

```sh
work=$(mktemp -d)
index="import-$(node -p 'crypto.randomUUID()')"
printf '%s\n' "$work" "$index"
cat > "$work/mapping.json" <<'JSON'
{"mappings":{"properties":{"sku":{"type":"keyword"},"price":{"type":"long"}}}}
JSON
cat > "$work/products.ndjson" <<'NDJSON'
{"index":{"_id":"a"}}
{"sku":"0042","price":95}
{"index":{"_id":"b"}}
{"sku":"0043","price":105}
NDJSON
node tools/import.mjs 19264 "$index" "$work/products.ndjson" "$work/mapping.json" "$work/progress.sqlite"
```

Save the actual directory and index name. To continue after interruption, use exactly the same arguments with `--resume`. Repeating a finished run verifies the target and count without reindexing.

```sh
node tools/import.mjs 19264 "$index" "$work/products.ndjson" "$work/mapping.json" "$work/progress.sqlite" --resume
```

## Input contract

- Supply an explicit RustSearch mapping as one JSON object, at most 1 MiB. All indexed fields must fit the mapping. Leave `mappings._meta` out of this file. The tool reserves it for identifying the new index.
- Each UTF-8 NDJSON pair contains one `index` action with only `_id`, then one JSON source object. Use LF or CRLF and a final newline. The pair including delimiters must fit 1 MiB.
- IDs must be unique within the file. Use 1 to 512 ASCII characters, starting with a letter or digit and continuing with letters, digits, dot, underscore, colon or hyphen. Generated IDs, alternate targets, updates, deletes, create actions and version options are rejected.
- The importer reads bounded chunks and validates framing, JSON and IDs before creating the target. It forwards the original source bytes. Field validation runs on the server. No existing index is reused for a fresh import. No index or checkpoint is deleted.

### Numeric fields

The first-document check compares integer literals exactly from `-9223372036854775808` through `18446744073709551615`, matching the signed and unsigned 64-bit JSON integer representations in the stored source. RustSearch represents larger magnitudes outside that interval as floating point. For example, `18446744073709551616` in a `double` field is compared as a double. A `long` field still requires a signed 64-bit integer.

Floating point can round distinct literals to the same value. Use JSON strings mapped as `keyword` for identifiers or digits that must remain exact. The importer sends the original source bytes unchanged.

## Checkpoints and failures

1. Before sending **any HTTP request**, the tool writes a private SQLite checkpoint containing the source path, device, inode, size, timestamps, SHA-256, mapping digest, port, index, unique IDs, batch hashes and a random 256-bit import identifier. When it prints `import intent committed`, the offset is zero and recovery is available. If validation or this first transaction fails, no HTTP writes have occurred. Use a fresh checkpoint for a new attempt.
2. On creation RustSearch stores that identifier in `mappings._meta.rustsearch_import_id`. If the client stops before the first document checkpoint, `--resume` can create the missing index or adopt one with the exact identifier. For an empty matching index the importer uses create-only semantics for the first document. If one document already exists, the expected ID and complete source must match. Any other count or mismatch stops the import. The first document's revision then becomes an additional check on the destination. The importer sends the same identifier as `X-RustSearch-Import-Id` on the first `_create` and every `_bulk` write. The writer checks it again before applying the write, guarding against an index replacement after the last mapping read. The initial index PUT carries the identifier only in the mapping.
3. Each subsequent batch contains at most 256 records and 1 MiB. The importer checks source identity, batch hash, index identifier and first document revision. It advances the transaction only after validating the bulk status, result count and every item ID and status. At completion it verifies the document count.
4. On resume the input is hashed again and compared with the checkpoint. A changed input, replacement file, mapping byte change, different endpoint, corrupted offset or changed anchor revision stops the run. This version uses checkpoint format 2 and refuses older checkpoints. Reindexing or restoring an index produces a new target, so do not resume an old checkpoint against a copy.
5. On a timeout or partial failure, successful rows of the unconfirmed batch may already exist. After fixing a transient failure, resume from the last committed boundary. Replaying stable IDs replaces those rows and can change their revision numbers. This is at-least-once delivery with unique final IDs. If a record or mapping is invalid, prepare a corrected immutable export and use a **new** index and checkpoint.

Keep the database and any SQLite journal together on a filesystem with reliable locking and sync. SQLite exclusive locking prevents a second importer from sharing the same checkpoint, including between commits. The OS releases the lock on process exit. Do not copy or replace a live checkpoint. Treat it as sensitive, trusted operator state because it contains record identifiers and paths. Integrity checks detect accidental mismatches. The index identifier is visible to mapping readers. It does not authenticate a caller, reserve a distributed lock or detect every edit by another writer.

Before adoption, compare representative documents and queries with the original source. Switching traffic, rollback and old-index cleanup remain separate operator decisions.

## Reproduce the interruption test

```sh
cargo build --locked -p rustsearch-server
node benchmarks/import.mjs
```

The test starts an authenticated CLI with temporary data. A local proxy withholds selected HTTP responses while the test kills the importer with SIGKILL before index creation, after index creation and after the first document write. It restarts the server and checks recovery at each boundary. It also checks concurrent checkpoint access, a preexisting or replaced target, an altered first document and an unexpected extra document.

Numeric checks cover literals just outside the signed and unsigned bounds and detect a one-unit change at either integer boundary even when JavaScript numbers round both values identically.

A separate 1,100-record interruption test verifies exact byte offsets with CRLF and multibyte text, unchanged first and final revisions, rejection of a corrupted offset and changed inputs, a partial batch retry, invalid operations, duplicate IDs and bounded input. The test removes its own temporary directory after shutting down its CLI.

The server uses serde_json's `float_roundtrip` parser for decimal inputs. The importer compares the resulting numbers exactly, without a tolerance. The regression test imports 100 consecutive fractions with denominator 13 and verifies every value in the stored source. Existing indexes written with older parsers are not rewritten.
