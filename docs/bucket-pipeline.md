# Summarize numeric histogram counts

RustSearch is designed as an alternative to OpenSearch for local full-text search.

To compare price bands, send this body to `POST /products/_search` on an
index with a numeric `price_cents` field.

```json
{
  "size": 0,
  "aggs": {
    "bands": {"histogram": {"field": "price_cents", "interval": 1000}},
    "entries": {"sum_bucket": {"buckets_path": "bands>_count"}},
    "mean": {"avg_bucket": {"buckets_path": "bands>_count"}},
    "quietest": {"min_bucket": {"buckets_path": "bands>_count"}},
    "busiest": {"max_bucket": {"buckets_path": "bands>_count"}}
  }
}
```

All four metrics read the emitted `doc_count` values from the same
[numeric histogram](histogram.md). Query filters apply before bucketing.
Hit pagination does not affect the metrics. A document contributes once to
each price band it occupies, so the sum can exceed the number of matches.

For counts 2, 0 and 2 at keys 0, 1000 and 2000, the sum is 4, the average
is 4/3 and the busiest result is `{"value":2,"keys":["0.0","2000.0"]}`.
Extrema return all tied keys in histogram order. Their strings use decimal
points for whole numbers and scientific notation for nonzero magnitudes
below 0.001 or at least 10,000,000. Use integer minor units to avoid
floating-point boundary and formatting differences.

- Empty intervals contribute zero, including any from `extended_bounds`.
  Intervals excluded by `min_doc_count` do not enter the calculation.
- If the histogram emits no buckets, the sum is zero and the other three
  values are null. Both extrema return empty key lists.
- With `?typed_keys=true`, the result prefixes are `simple_value#` for sum
  and average, and `bucket_metric_value#` for minimum and maximum. Keep
  the original histogram name in the request path.

## Limits

Only a top-level sibling numeric histogram is accepted. Its name must use
1 to 128 ASCII letters, digits, hyphens or underscores. The sole option is
a string `buckets_path` ending in `>_count`. Missing targets, chained
pipelines, date histograms, scripts, formatting and gap policies are rejected.

The request limit of 16 top-level aggregations includes the source and all
pipelines. Each reduction visits at most 1,024 buckets and performs no
additional index scan.

Run `node benchmarks/bucket-pipeline.mjs PORT [SECOND_PORT]` on disposable
loopback servers to compare fixed expectations with and without typed keys.
The probe removes its own randomly named index.
