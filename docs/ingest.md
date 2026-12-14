# Local ingest pipelines

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main, an administrator can preview and apply a sequence of transformations before a document is indexed. The transformed JSON becomes the stored source. Keep a separate original if it must remain unchanged. Ordinary writes without a pipeline stay unchanged.

## Try it locally

Use a disposable local instance with a fresh index name and pipeline name. This example assumes authentication is disabled on loopback.

```sh
base=http://127.0.0.1:19264
curl -fsS -X PUT "$base/_ingest/pipeline/catalog-clean" -H 'Content-Type: application/json' \
  -d '{"processors":[{"trim":{"field":"label"}},{"lowercase":{"field":"label"}},{"remove":{"field":"temp","ignore_missing":true}}]}'
curl -fsS "$base/_ingest/pipeline/catalog-clean/_simulate" -H 'Content-Type: application/json' \
  -d '{"docs":[{"_source":{"label":" CAFÉ ","temp":1}},{"_source":{}}]}'
curl -fsS -X PUT "$base/catalog/_doc/0042?pipeline=catalog-clean" -H 'Content-Type: application/json' \
  -d '{"label":" CAFÉ ","temp":1}'
curl -fsS "$base/catalog/_source/0042"
```

The first simulated source becomes `{"label":"café"}`. The second item has an error because the label is absent. Inspect every result before writing.

## Scope

- Use GET on `/_ingest/pipeline` or `/_ingest/pipeline/{id}` to read definitions. PUT replaces one definition. DELETE removes it. No wildcards. When CLI authentication is enabled, administration, simulation and application require an admin token.
- GET and POST support named simulation with `docs` or inline simulation at `/_ingest/pipeline/_simulate` with `pipeline` and `docs`. Each of 1 to 32 documents requires an object in `_source`. Optional string `_id` and `_index` pass through. The simulation omits generated metadata and timestamps. It checks transformations only. Mapping validation happens on write.
- Supply `pipeline` once on a single index or create write. The server pins one definition before mapping inference. Processor errors stop that write.
- On an existing physical index, PUT or POST to `/{index}/_bulk?pipeline=catalog-clean` to apply one pinned definition to all index and create actions. Delete actions pass through unchanged. Inspect each item. A processor failure returns status 400 for that item and leaves its previous document unchanged. Other valid items can still commit. Each transformed source is limited to 1 MiB. More than 8 MiB of combined transformed sources rejects the entire request before any write with HTTP 413.
- On main, [global bulk](global-bulk.md) accepts one named pipeline for all existing physical targets. Its 8 MiB transformed budget spans the entire request.
- No automatic pipeline, import marker, update, reindex or per-item pipeline selection.
- Use 1 to 16 processors on simple top-level fields. The exact field `@timestamp` is also allowed. For example, use `{"rename":{"field":"observed","target_field":"@timestamp"}}` to preserve an event timestamp and its offset. Simulation checks the transformation only. Map the destination as `date` to reject invalid dates on writes. Remove pipelines using this field before reverting to a build that rejects it at startup. The supported names are `trim`, `lowercase`, `uppercase`, `rename` with `target_field`, `remove`, `convert` (see below) and `set` with a literal number, boolean or string up to 1024 bytes. The list also includes `split` and `join`. Both join and set lack `ignore_missing`. Rename rejects existing targets. String transforms accept up to 64 KiB. No field paths, arrays for trim or case changes, scripts, templates or failure handlers.
- Up to 64 definitions of at most 16 KiB each, 1 MiB catalog. Simulation requests and transformed single writes have a 1 MiB input limit. A transformed write also has a 1 MiB output limit. The definitions persist locally in the data directory. They are outside document replication and snapshot restore. Recreate them on other writers before switching traffic.

Run `node benchmarks/ingest.mjs RUST_PORT REFERENCE_PORT` against disposable servers. It checks stored definitions, inline and named previews with both methods, transformed source, failed replacement, conversion, mixed bulk outcomes and removal.

## Convert values on main

Preview a conversion with `POST /_ingest/pipeline/_simulate` before using it on a live feed.

```json
{
  "pipeline": {
    "processors": [
      {"convert":{"field":"raw","type":"integer","target_field":"quantity"}},
      {"convert":{"field":"available","type":"boolean","ignore_missing":true}}
    ]
  },
  "docs":[{"_source":{"raw":"007","available":"TRUE"}}]
}
```

The result keeps `raw` as `"007"`, writes the number 7 to `quantity` and stores `available` as true. Without `target_field`, conversion replaces the input. A specified target is overwritten on success. Use a separate target to preserve identifiers with significant leading zeros.

| Type | Accepted inputs |
| --- | --- |
| `integer` | Signed 32-bit integer or decimal text within that range |
| `long` | Signed 64-bit integer or decimal text within that range |
| `boolean` | JSON boolean or the strings true and false, ignoring ASCII case |
| `string` | Text, signed 64-bit integer or boolean. Booleans become lowercase text. |

Type names ignore ASCII case. Decimal text permits a leading plus or minus and ASCII digits. Whitespace, fractions, exponent notation, hex and non-ASCII digits fail numeric conversion. JSON floating-point inputs, objects and nested arrays fail conversion. OpenSearch 3.9.0 accepts some additional forms such as hexadecimal integers and object-to-string conversion.

A flat array converts element by element. An invalid or null element fails the whole document. Empty arrays stay empty. With `ignore_missing: true`, a missing or null field leaves the target unchanged. Invalid values still fail. Each document has a shared budget of 1024 scalar inputs and 64 KiB of input string data across all convert steps. Repeated conversions count again. In simulation an error belongs to that document. A failed write leaves a previous version intact.

## Split and join product labels on main

Try this body with `POST /_ingest/pipeline/_simulate` before indexing.

```json
{
  "pipeline":{"processors":[
    {"split":{"field":"tags","separator":",","target_field":"parts"}},
    {"join":{"field":"parts","separator":" / ","target_field":"title"}}
  ]},
  "docs":[{"_source":{"tags":"red,,café,"}}]
}
```

The title becomes `red /  / café`. Split accepts a single comma, semicolon,
colon, slash, hyphen, space or tab. It drops trailing empty parts, keeps
interior empty parts and maps empty input to one empty string. No regex,
quoting or CSV escapes. Only split supports `ignore_missing` here. Join
takes a flat array of strings and a separator of 1 to 32 UTF-8 bytes.
An empty array produces an empty string. Both steps replace the input
field unless you set a target, which they overwrite if present.

Each document shares a budget of 1024 parts (including discarded parts
and parts read again by join) and 64 KiB of split input plus join output.
Remove definitions using these processors before a downgrade.
