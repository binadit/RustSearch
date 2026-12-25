# Page through exact keyword counts

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use one `composite` aggregation on a single reader to list every matching
keyword in ascending order. For example, count products by brand in the
current catalogue. Map `brand` and `catalogue` as keyword fields.

```http
POST /products/_search
Content-Type: application/json

{
  "size": 0,
  "query": {"term": {"catalogue": "current"}},
  "aggs": {
    "brands": {
      "composite": {
        "size": 2,
        "sources": [{"brand_name": {"terms": {"field": "brand", "order": "asc"}}}]
      }
    }
  }
}
```

The outer size controls hits only. The inner size controls buckets.
A product tagged with both brands counts once in each bucket. Repeating
a brand on a single product does not increase its count. Absent and null
values contribute nothing. An empty string is a valid key.

Example value of `aggregations.brands` for one page

```json
{
  "buckets": [
    {"key": {"brand_name": "Aster"}, "doc_count": 8},
    {"key": {"brand_name": "Blue"}, "doc_count": 3}
  ],
  "after_key": {"brand_name": "Blue"}
}
```

Pass the complete returned `after_key` as the next request's
`aggs.brands.composite.after`. Keep the query and source unchanged.
The boundary is exclusive. A short page still has an `after_key`.
Stop at an empty bucket array without a cursor. Each request scans its
own current reader. Concurrent writes, refreshes or alias changes can
alter later pages. Use a stationary index for a consistent export.

## Supported scope

- Both `aggs` and `aggregations` are accepted. With `typed_keys=true`
  the response name becomes `composite#brands`. The source label remains
  unchanged. The same aggregation works in single-reader multi-search items.
- Use one source and one top-level aggregation. No children, siblings,
  `distinct_by`, candidate queries, nested fields, scripts, missing buckets,
  descending order or multi-reader searches. A [shard router](shards.md#merged-aggregations)
  merges the pages of one index over its shards.
- Use an exact keyword field, including a mapped `.keyword` subfield.
  The source uses bytewise UTF-8 order. Case and leading zeroes matter.
  The aggregation and source names are nonblank and at most 128 UTF-8
  bytes each. The cursor value is a string up to 8,192 UTF-8 bytes.
- Page size defaults to 10 and accepts 1 through 1,000. The collector
  retains at most one page of keys. It reads keyword fast fields over
  all matching live documents, independently of hit pagination.
- The match limit is 100,000 documents. Each visited keyword occurrence
  costs 128 units plus its UTF-8 byte length against a budget of
  64,000,000 units, including duplicates and skipped keys. Cancellation
  is checked during scanning and output. The serialized aggregation
  value, including escaped labels and the cursor, may use at most 1 MiB.
  Exceeding a limit fails the search without partial counts.
- Rust callers can set `Search.composite` to `Some(Composite { ... })`
  and read the named value from `SearchResult.metrics`. Update exhaustive
  struct literals with `composite: None` or use `..Search::default()`.

Run `node benchmarks/composite.mjs RUST_PORT OPENSEARCH_PORT` on
disposable loopback servers. The probe creates and deletes a unique
index per server. It checks every page against hand-counted results,
including updates, deletions, duplicate terms and a missing boundary key.
