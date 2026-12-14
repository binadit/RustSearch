# Resume an NDJSON import on one local RustSearch writer

[tools/import.mjs](../tools/import.mjs) loads a fixed dataset into a **new disposable index**. Keep the existing index serving traffic. Use Node.js 22.13 or newer with built-in `node:sqlite`. Some Node versions print an experimental SQLite warning.

Use a trusted machine, an immutable local input file and a private working directory. Allow space for both the new RustSearch index and a local SQLite database containing every document ID and the batch boundaries. Give this process exclusive use of the target and checkpoint for the entire job, including interruptions. Do not let other clients write, delete, rename or swap the index. The tool uses plain HTTP only on 127.0.0.1. On an authenticated CLI, inject the admin bearer token through `RUSTSEARCH_TOKEN`. Never pass a token as a command argument.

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

- Supply an explicit RustSearch mapping as one JSON object, at most 1 MiB. All indexed fields must fit the mapping.
- Each UTF-8 NDJSON pair contains one `index` action with only `_id`, then one JSON source object. Use LF or CRLF and a final newline. The pair including delimiters must fit 1 MiB.
- IDs must be unique within the file. Use 1 to 512 ASCII characters, starting with a letter or digit and continuing with letters, digits, dot, underscore, colon or hyphen. Generated IDs, alternate targets, updates, deletes, create actions and version options are rejected.
- The importer reads bounded chunks and validates framing, JSON and IDs before creating the target. It forwards the original source bytes. Field validation runs on the server. No existing index is reused for a fresh import. No index or checkpoint is deleted.

## Checkpoints and failures

1. The tool reserves a new private SQLite file and records the source path, device, inode, size, timestamps, SHA-256, mapping digest, port, index, unique IDs and per-batch hashes. Keep the database and any SQLite journal together on a filesystem with reliable locking and sync. The checkpoint contains record identifiers and paths. Treat it as sensitive, trusted operator state.
2. The first real document is written separately. Its RustSearch revision identifies the target across restarts. Once that write succeeds, the first SQLite transaction commits. The tool prints the committed row count and byte offset. A crash before this first checkpoint may leave a disposable index with no usable checkpoint. Start again with a fresh name and checkpoint.
3. Each subsequent batch contains at most 256 records and 1 MiB. The importer checks source identity, batch hash and target revision. It advances the transaction only after validating the bulk status, result count and every item ID and status. At completion it verifies the document count. The import does not reserve a distributed lock or detect every possible edit by another writer.
4. On resume the input is hashed again and compared with the checkpoint. A changed input, replacement file, mapping byte change, different endpoint, corrupted offset or changed anchor revision stops the run. Checkpoint integrity checks detect accidental mismatches. They do not authenticate an untrusted database.
5. On a timeout or partial failure, successful rows of the unconfirmed batch may already exist. After fixing a transient failure, resume from the last committed boundary. Replaying stable IDs replaces those rows and can change their revision numbers. This is at-least-once delivery with unique final IDs. If a record or mapping is invalid, prepare a corrected immutable export and use a **new** index and checkpoint.

Before adoption, compare representative documents and queries with the original source. Switching traffic, rollback and old-index cleanup remain separate operator decisions.

## Reproduce the interruption test

```sh
cargo build --locked -p rustsearch-server
node benchmarks/import.mjs
```

The test starts an authenticated CLI with temporary data, kills the importer after a checkpoint, restarts the server and resumes 1,100 records. It verifies exact byte offsets with CRLF and multibyte text, unchanged first and final revisions, rejection of a corrupted offset and changed inputs, a replacement index at the same endpoint, a partial batch retry, invalid operations, duplicate IDs and bounded input. The test removes its own temporary directory after shutting down its CLI.
