# Count and measure an exact subset

RustSearch is designed as an alternative to OpenSearch for local full-text search.

A top-level `filter` aggregation adds one bucket to a normal search. It counts matching documents within the outer query. It leaves the returned hits and sibling aggregations unchanged.

For example, send this body to `POST /products/_search` with `available` mapped as boolean, `brand` as keyword and `price_cents` as long.

```json
{
  "size": 0,
  "query": {"term": {"available": true}},
  "aggs": {
    "acme": {
      "filter": {"term": {"brand": "Acme"}},
      "aggs": {
        "prices": {"stats": {"field": "price_cents"}}
      }
    }
  }
}
```

With two available Acme documents, one holding prices `[100,100,250]` and the other missing a price, the result includes this object.

```json
{
  "aggregations": {
    "acme": {
      "doc_count": 2,
      "prices": {"count": 3, "min": 100, "max": 250, "sum": 450, "avg": 150.0}
    }
  }
}
```

A document counts once even if the keyword occurs several times. Numeric metrics count all non-null values, including duplicates. An empty bucket has `doc_count: 0`, zero sum and value count, and null minimum, maximum and average. Omit the child aggregations for a count alone. With `?typed_keys=true` the example names become `filter#acme` and `stats#prices`.

## Supported subset

- One exact `term` with a string of 1 through 8,192 UTF-8 bytes on a keyword field or its mapped virtual `.keyword` form. Case and whitespace matter. Nested fields, arbitrary queries and term options are unsupported.
- Optional `aggs` or `aggregations` with named `avg`, `min`, `max`, `sum`, `value_count` or `stats` children on long or double fields. Each child accepts only `field`. Blank child names and `doc_count` are reserved. No sub-buckets, pipelines or scripts.
- At most 16 top-level aggregations and 16 numeric children across all filters combined. The standard limit of 100,000 outer matches applies before filtering. The shared 64,000,000-byte aggregation budget covers the temporary address capacity of each filter with children and the numeric values processed. Over-budget requests fail without sampled counts.
- Each filter intersects exact term postings with the full sorted set of live outer matches on the same reader. Pagination, including `size: 0`, does not truncate the bucket. No second index-wide result set is collected. Scans check cancellation between segments and in blocks.
- Embedded Rust users can set `Search.filter_aggregations` to a map of names to `FilterAggregation`. Results share the `SearchResult.metrics` map with top-level metrics. When constructing a search, use `..Search::default()` for unused options.

## Reproduce

Run `node benchmarks/filter-aggregation.mjs 19264 19263` against disposable local servers. Each probe creates and deletes one temporary index. Fourteen comparisons cover typed and untyped keys, case-sensitive terms, repeated labels and prices, missing values, filtered and empty sets, pagination and all six supported child metrics. Tests also cover cancellation, deleted rows, invalid fields and limits.
