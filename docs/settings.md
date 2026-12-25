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

`GET /{index}/_settings/{name}` returns selected settings by their full name, such as `index.number_of_shards`. It takes up to 64 comma-separated names or patterns with `*`, or `_all`. An index without a selected setting is left out, so an unknown name gives `{}`. `_setting` is accepted as the older spelling. `GET /_settings` and `GET /_settings/{name}` cover every physical index and need the admin grant.

OpenSearch also returns fields such as `uuid`, `creation_date` and `version`. RustSearch does not. `PUT /{index}/_settings` changes only the [write block](block.md), which then appears as `blocks`. Every other change, `flat_settings`, `include_defaults` and other query options are not supported.

## Evidence

`server/tests/settings.rs` checks six accepted spellings and thirteen refused ones, eleven selections by name and four refused requests. `node benchmarks/document-reference.mjs RUSTSEARCH_PORT OPENSEARCH_PORT` compares creation with one shard and no replicas, the three returned values, the reads by name and across all indexes and the error for a missing index. It passed on main and on the official OpenSearch 3.9.0 container image.
