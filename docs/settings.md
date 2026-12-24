# Index settings

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main, index creation accepts a `settings` object next to `mappings`. Every physical index has one shard and no replicas, so only those values are accepted. Clients that send `number_of_shards: 1` and `number_of_replicas: 0` work unchanged.

```json
{
  "settings": {"number_of_shards": 1, "number_of_replicas": 0},
  "mappings": {"properties": {"kind": {"type": "keyword"}}}
}
```

The same values may be written as strings, under `index` or with an `index.` prefix. Every other value or setting returns HTTP 400 and creates nothing: more shards, replicas, `refresh_interval`, `analysis` and a setting given twice. OpenSearch accepts these. To spread an index use the experimental [shard router](shards.md). For copies use a [write group](cluster.md).

`GET /{index}/_settings` needs a read grant and returns the values in the OpenSearch shape. A data stream reports each backing index.

```json
{"tickets": {"settings": {"index": {"number_of_shards": "1", "number_of_replicas": "0", "provided_name": "tickets"}}}}
```

OpenSearch also returns fields such as `uuid`, `creation_date` and `version`. RustSearch does not. Settings changes through `PUT /{index}/_settings`, global settings and named settings are not supported.

## Evidence

`server/tests/settings.rs` checks six accepted spellings and thirteen refused ones. `node benchmarks/document-reference.mjs RUSTSEARCH_PORT OPENSEARCH_PORT` compares creation with one shard and no replicas, the three returned values and the error for a missing index. It passed on main and on the official OpenSearch 3.9.0 container image.
