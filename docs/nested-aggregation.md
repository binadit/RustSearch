# Count children of matching records

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main, use one `nested` aggregation to count offers, variants or other
objects inside matching parent records. Declare a [nested mapping](nested.md)
before loading data. The published beta.1 does not provide this feature.

For example, create a local index and insert two offers for one product.

```http
PUT /products
{"mappings":{"properties":{"market":{"type":"keyword"},"offers":{"type":"nested","properties":{"tags":{"type":"keyword"}}}}}}

PUT /products/_doc/a
{"market":"retail","offers":[{"tags":["blue","red","blue"]},{"tags":"blue"}]}

POST /products/_search
{
  "size": 0,
  "query": {"term": {"market": "retail"}},
  "aggs": {
    "offers": {
      "nested": {"path": "offers"},
      "aggs": {"tags": {"terms": {"field": "offers.tags", "size": 1}}}
    }
  }
}
```

The parent hit total is one. The aggregation counts two offers. Blue
occurs twice in the first offer and once in the second, so it counts
toward two distinct offers. The omitted red bucket contributes one.

```json
{
  "offers": {
    "doc_count": 2,
    "tags": {
      "doc_count_error_upper_bound": 0,
      "sum_other_doc_count": 1,
      "buckets": [{"key": "blue", "doc_count": 2}]
    }
  }
}
```

The aggregation visits all children of **every matching parent**, including
siblings that did not satisfy a nested query. Pagination affects the hits
only. A single object counts once. An empty object also counts once.
Missing paths, nulls and empty arrays add no children. Missing or null
keyword values add no terms. An offer may contribute to several buckets.

## Supported scope

- One top-level `nested` aggregation with a top-level mapped path. Omit
  child aggregations for a count alone or supply one `terms` aggregation
  on a direct keyword child with its fully qualified field name.
- Bucket size defaults to 10 and accepts 1 through 1,000. Sort by descending
  object count and then ascending key. Names are 1 to 128 UTF-8 bytes.
  The child name `doc_count` is reserved. With `typed_keys=true` response
  names start with `nested#` and `sterms#`.
- Keyword children accept a string or up to 64 array entries, including
  nulls. Each string is at most 8,192 UTF-8 bytes. Long and boolean children
  remain scalar. The limit of 32 non-null objects per path per parent still
  applies. Original source arrays are preserved.
- Exact queries only. No collapse, approximate candidate queries, sibling
  aggregations, child filters, reverse nesting or multi-level grouping.
- At most 100,000 matched parents, 16 MiB of stored JSON across those
  parents, 100,000 child objects and 10,000 distinct keys. Each non-null
  term occurrence, including duplicates, consumes 128 plus its UTF-8 byte
  length from a 64,000,000-byte work budget. A small bucket size does not
  bypass the limits. Exceeding a limit fails the request.
- Aggregation uses the same reader as the parent query. Checked searches
  poll for cancellation while visiting parents, children, values and output
  buckets. A single document read, JSON decode or bounded sort can finish
  before the next check. Cancellation does not return partial counts.

Run `node benchmarks/nested-aggregation.mjs 19264 19263` against disposable
loopback RustSearch and single-shard OpenSearch instances. The comparison
checks empty and populated indexes, typed and truncated buckets, parent
and nested filters, replacements and deletions. It deletes only the random
index it created on each server.
