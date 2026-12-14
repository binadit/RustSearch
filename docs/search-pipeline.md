# Named search filters (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

An administrator can reuse a saved exact filter on a search. The selected
pipeline intersects the query with the filter before ranking, pagination and
aggregation. A caller selecting no pipeline runs an ordinary search. Keep
document access controls separate. This option cannot enforce tenant isolation.

## Example

Use a disposable local instance with authentication disabled. With CLI
authentication enabled, both managing and applying a pipeline require admin
authority. Never put tokens in URLs.

```sh
base=http://127.0.0.1:19264
curl -fsS -X PUT "$base/parts" -H 'Content-Type: application/json' -d '{
  "mappings":{"properties":{"state":{"type":"keyword"},"name":{"type":"text"}}}
}'
curl -fsS -X PUT "$base/parts/_doc/1" -H 'Content-Type: application/json' \
  -d '{"state":"available","name":"paper tray"}'
curl -fsS -X PUT "$base/_search/pipeline/in-stock" -H 'Content-Type: application/json' -d '{
  "request_processors":[{"filter_query":{"query":{"term":{"state":"available"}}}}]
}'
curl -fsS -X POST "$base/parts/_search?search_pipeline=in-stock" \
  -H 'Content-Type: application/json' -d '{"query":{"match":{"name":"tray"}}}'
```

The example finds document 1. Adding a condition requiring state "sold"
would yield zero matches. Selecting this pipeline with an empty body searches
all available parts. The original source remains unchanged.

## Contract

- GET `/_search/pipeline` lists local definitions. GET, PUT and DELETE
  `/_search/pipeline/{id}` read, replace and remove one exact name. No patterns.
  Use the same name rules as for indexes. A missing definition on GET or
  DELETE gives HTTP 404. One active search retains its selected definition
  through replacement or deletion.
- Include one `request_processors` element as shown above and optionally
  a string `description`. The term requires a single string (up to 8192 UTF-8
  bytes), signed 64-bit integer or boolean. The server verifies the field
  and value against a non-nested keyword, long or boolean at search time.
- Select once via `search_pipeline` on GET or POST `/{index}/_search`. The filter
  uses one of the 32 Boolean clause slots. A query consisting of should clauses
  still requires at least one match, even with an explicit minimum of zero.
  Higher minima are preserved. An unknown pipeline, duplicate selection,
  incompatible mapping or unsupported query fails with HTTP 400. No default
  or inline pipeline, k-NN combination, multi-search selection, scripts,
  response processing or count route support.
- Up to 64 definitions, 16 KiB per definition and 1 MiB for the serialized
  catalog. The separate local file `.search-pipelines.json` survives restart.
  Corrupt metadata prevents startup. Ingest pipelines have an independent
  namespace. Index snapshots do not transfer these definitions and followers
  refuse catalog writes. Recreate required definitions on a new writer
  before selecting them.

## Comparison

Run `node benchmarks/search-pipeline.mjs 19264 19263` against disposable
loopback servers. The probe creates and deletes random names. RustSearch
and OpenSearch 3.9.0 passed eight queries with bucket counts, plus an
unfiltered control, pipeline replacement and selection after deletion.
These checks compare IDs and counts. They do not establish score parity.
