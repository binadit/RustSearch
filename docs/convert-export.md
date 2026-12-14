# Convert a verified v1 export for import

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use [tools/convert-export.mjs](../tools/convert-export.mjs) with Node.js
22.13 or newer on Linux or macOS. Run locally in a private, trusted
directory with hard links. Supply one immutable [v1 export](export.md)
and an unused output path. Keep the two files separate. Conversion
performs no network calls and needs no credentials.

```sh
node tools/convert-export.mjs products.ndjson products.bulk.ndjson
```

The converter uses the [same verifier](../tools/export-records.mjs) as
the export comparison tool. It checks ordered unique ASCII IDs, exact
record encoding, per-source SHA-256, the final record digest, total count
and file stability. Hashes detect inconsistencies. Obtain files from
a trusted source because anyone who changes the file can also recalculate
its hashes. Do not edit the source while the verifier is reading it.

The output has two UTF-8 lines per document. The first is an index action
with the original explicit ID. The second contains exactly the compact
JSON source from the verified record. Both end with LF. For example,

```ndjson
{"index":{"_id":"a"}}
{"title":"Example","value":9223372036854775807}
```

The converter preserves numeric tokens, including large integer literals
and trailing decimal zeros. Review [target numeric limits](import.md#numeric-fields)
before importing. A destination can round floating point or reject a
value outside the mapped field range.

## Publication and limits

- The input limit is 256 MiB with at most 100,000 records. Each input
  line and each output pair must fit 1 MiB, including line endings.
  A valid empty snapshot is rejected because the importer requires a
  first document for resume verification.
- The converter streams pairs to a private 0600 sibling file. It checks
  the final manifest before synchronizing and closing the file. A hard
  link publishes the result without overwriting an existing file or
  symlink. An interruption can leave a private `.convert-*` file.
  Never import a temporary file. After a cleanup error a complete
  destination might already exist.
- Success exits 0 and prints a JSON object with `count` and `sha256`.
  This digest covers the entire **bulk output**, including both LF bytes
  in each pair. The export manifest hashes different bytes. Failure
  exits 1 with a fixed message. Both files contain the full documents.

## Test a new local target

Use the [resumable importer](import.md) with a separately reviewed
mapping, a new disposable index and a fresh checkpoint. Conversion
does not transfer field definitions, aliases, permissions, deletions,
revision history or changes since the snapshot. Confirm the target
count, IDs, field values and representative queries before any cutover.

```sh
node tools/import.mjs 19264 products-test products.bulk.ndjson mapping.json progress.sqlite
```

To reproduce the synthetic test, run `cargo build --locked -p rustsearch-server`
then `node benchmarks/convert-export.mjs`. It starts its own authenticated
loopback server, converts and imports a synthetic export and reads back
every document, including signed 64-bit extrema. Separate cases reject
tampering, missing and repeated IDs, invalid manifests, symlinks and
attempts to replace a destination. Run `node benchmarks/compare-exports.mjs`
for the shared verifier's regression cases.
