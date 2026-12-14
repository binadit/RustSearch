# Local ingest pipelines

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
- No automatic pipeline, import marker, update, reindex, global bulk or per-item pipeline selection.
- Use 1 to 16 processors on simple top-level fields. The supported names are `trim`, `lowercase`, `uppercase`, `rename` with `target_field`, `remove` and `set` with a literal number, boolean or string up to 1024 bytes. Only set lacks `ignore_missing`. Rename rejects existing targets. String transforms accept up to 64 KiB. No field paths, arrays for text transforms, scripts, templates or failure handlers.
- Up to 64 definitions of at most 16 KiB each, 1 MiB catalog. Simulation requests and transformed single writes have a 1 MiB input limit. A transformed write also has a 1 MiB output limit. The definitions persist locally in the data directory. They are outside document replication and snapshot restore. Recreate them on other writers before switching traffic.

Run `node benchmarks/ingest.mjs RUST_PORT REFERENCE_PORT` against disposable servers. It checks stored definitions, inline and named previews with both methods, transformed source, failed replacement and removal.
