# Convert a CSV catalog for a resumable import

RustSearch is designed as an alternative to OpenSearch for local full-text search.

[tools/csv.mjs](../tools/csv.mjs) converts one immutable CSV export to a new
NDJSON file offline. Use Node.js 22.13 or newer. It needs no packages, network,
credentials or running server. The separate [importer](import.md) accepts
this output and the same mapping. It owns the checkpoint and handles recovery.

## Example

Run from the checkout in a private working directory. Allow space for the
CSV, the NDJSON file, the importer's SQLite checkpoint and a new index.

```sh
work=$(mktemp -d)
cat > "$work/products.csv" <<'CSV'
ean,name,price_cents,available
000042,"Travel bag, blue",12900,true
000043,"Desk lamp, 12"" shade",4900,false
CSV
cat > "$work/mapping.json" <<'JSON'
{"mappings":{"properties":{"ean":{"type":"keyword"},"name":{"type":"text"},"price_cents":{"type":"long"},"available":{"type":"boolean"}}}}
JSON
node tools/csv.mjs "$work/products.csv" "$work/mapping.json" ean "$work/products.ndjson"
```

Here `ean` is the ID column. The first pair in the output is:

```ndjson
{"index":{"_id":"000042"}}
{"ean":"000042","name":"Travel bag, blue","price_cents":12900,"available":true}
```

For an authorized local writer on port 19264 and a **fresh** index:

```sh
index="products-$(node -p 'crypto.randomUUID()')"
node tools/import.mjs 19264 "$index" "$work/products.ndjson" "$work/mapping.json" "$work/progress.sqlite"
```

Use the importer instructions for credentials and `--resume`. Preserve the exact
NDJSON file and mapping for resume. ID uniqueness is checked on disk by the
importer before it contacts the server. Successful conversion alone does not
prove unique IDs. Verify the count and sample documents before switching traffic.

## Format and failure policy

- Supply non-symlink regular files. Use UTF-8, an optional leading BOM, commas,
  and LF or CRLF between records. The last newline is optional. Quote a field
  with double quotes to preserve commas and embedded line breaks. Double each
  literal quote inside a quoted field. No whitespace trimming or type inference.
- Use one header plus at least one data record. Every mapped name must appear
  exactly once, in any order. Each record must have the same number of columns.
  Only flat fields with a single `type` property are accepted. No dotted names,
  arrays, extra mapping options or reserved importer metadata.
- Map the ID as `keyword`. It remains in the source. Use 1 to 512 ASCII
  characters beginning with a letter or digit, then letters, digits, dot,
  hyphen, underscore or colon. Keep codes and leading zeros in string columns.
- `keyword` (up to 8,192 UTF-8 bytes) and `text` retain empty strings.
  Empty numeric, date and boolean fields become JSON null, quoted or unquoted.
  Use canonical signed decimal integers for `long` in the exact signed 64-bit
  range, JSON numbers for `double` (finite binary64), lowercase `true` or
  `false` for `boolean`, and calendar dates from 1677-09-22 through 2262-04-11
  in `YYYY-MM-DD` form for `date`. Timestamps are outside this converter's scope.
- The converter reads 64 KiB chunks and holds one logical record at a time.
  Limits are 256 columns, 1 MiB for the mapping, 1 MiB per CSV record including
  its first terminator byte, and 1 MiB per encoded NDJSON pair including both
  line feeds. An oversized or malformed record stops conversion.
- The converter writes a private staging file beside the requested output,
  syncs it and publishes by an exclusive hard link. Existing paths are never
  replaced. Use a private local filesystem with hard link support. On a
  normal error the staging file is removed. An interrupted process can leave
  a private `.rustsearch-csv-*` file. Never import such a partial file.
  A corrected export needs a fresh output path and a new import checkpoint.

Build the CLI and run `node benchmarks/csv.mjs` to reproduce conversion,
error handling, exact integer preservation, import, resume and duplicate-ID
rejection with a private temporary server on loopback.
