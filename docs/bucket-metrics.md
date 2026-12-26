# Numbers per group, price band or period (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Which brands have the highest average price, and how many products lie in
each price band? One search answers both. The numbers are exact and cover all
matching documents, not only the returned page.

```json
{
  "size": 0,
  "query": {"term": {"available": true}},
  "aggs": {
    "brands": {
      "terms": {"field": "brand", "size": 5, "order": {"mean": "desc"}},
      "aggs": {"mean": {"avg": {"field": "price_cents"}}}
    },
    "bands": {
      "range": {"field": "price_cents", "ranges": [
        {"to": 5000}, {"from": 5000, "to": 10000}, {"key": "expensive", "from": 10000}
      ]},
      "aggs": {"stock": {"sum": {"field": "stock"}}}
    }
  }
}
```

## terms

- Children are `avg`, `min`, `max`, `sum`, `value_count` and `stats` on long
  or double fields. They count every value in a list, also repeated ones.
- A `cardinality` child gives the exact number of different values of a
  keyword or long field, such as the number of models per brand.
- `order` takes `_count`, `_key`, the name of a child or one number of a
  `stats` child, such as `prices.avg`, each with `asc` or `desc`. The default
  is the highest count first. Equal buckets follow in ascending order of key.
- A bucket without a value for the metric in `order` comes last, in both
  directions.
- `sum_other_doc_count` adds the counts of the buckets that `size` left out.
- A document without a value is in no bucket. One with several values is in
  each of their buckets, once.

## range

- 1 to 64 ranges on a long or double field, each with `from`, `to` or both.
  `from` belongs to the range and `to` does not. Ranges can overlap.
- Buckets come in ascending order of `from` and then `to`, also when empty.
- Without `key` the name is built from the bounds, such as `*-5000.0`.
- A document counts once per range, also with several values inside it.

## date_range

```json
{"periods": {"date_range": {"field": "sold_at", "ranges": [
  {"to": "2026-04-01"}, {"key": "spring", "from": "2026-04-01", "to": "2026-07-01"}
]}}}
```

- The same rules as `range`, on a date field. A bound is a date, which means
  midnight UTC, or an RFC 3339 time with an offset, in whole milliseconds.
- Each bucket shows its bounds as `from` and `to` in milliseconds since 1970
  and as `from_as_string` and `to_as_string` in UTC. Without `key` the name is
  built from those, such as `*-2026-04-01T00:00:00.000Z`.
- No calculations such as `now-1d`, no `format`, `time_zone` or `missing`.
  Compute a relative date in the client.

## histogram and date_histogram

```json
{"months": {
  "date_histogram": {"field": "sold_at", "calendar_interval": "month"},
  "aggs": {"revenue": {"sum": {"field": "price_cents"}}}
}}
```

Every option of a [numeric](histogram.md) or [date histogram](date-histogram.md)
works with the same children as above. An empty bucket has a sum and count of
zero and null for the other numbers. The children can be metrics or the
[pipelines on the count](bucket-pipeline.md), not both. A pipeline next to the
histogram still reads its counts, not a metric.

## cardinality

```json
{"aggs": {"models": {"cardinality": {"field": "model"}}}}
```

The number of different values over all matches or in each bucket. RustSearch
counts exactly, where OpenSearch can estimate. There is no
`precision_threshold`. Values that do not fit in the shared budget give 400,
not an estimate.

[Filter buckets](filter-aggregation.md) take the same children.

## Limits

- At most 16 aggregations per request and 16 children in all buckets,
  [filters](filter-aggregation.md) and histograms together.
- The standard limits of 100,000 matches and a shared budget of 64,000,000
  bytes apply. A request over a limit returns 400 and no estimate.
- `terms` with an order or metrics needs a keyword field and at most 10000
  buckets. Several `terms` that each have one `cardinality` child and no order
  must count the same keyword field. An `order` lifts that.
- No buckets inside buckets, `min_doc_count`, a `missing` option, `include`,
  `exclude` or `keyed`.
- A token with a [filter or view grant](rotation.md) can use metrics under
  `terms` and
  histograms on fields that it may see. `order`, `range` and
  `date_range` return 403.
- A [shard router](shards.md#merged-aggregations) gives the same answers,
  except that it refuses an average of longs whose sum exceeds 64 bits.

In the library, set `Search.groups` to a map of names to `GroupAggregation`.

## Evidence

`node benchmarks/bucket-metrics.mjs PORT [OPENSEARCH_PORT]` loads 700
generated rows with missing, repeated and multiple values in seven requests.
153 aggregations over all rows, a selection and no rows must equal the buckets
that the script computes from the rows itself. 51 requests are refused.
`node benchmarks/shards.mjs BINARY` compares eighteen of these aggregations per
query with one unsharded server. The comparison with a running OpenSearch has
not been run yet.
