# Summarize histogram counts

RustSearch is designed as an alternative to OpenSearch for local full-text search.

To compare price bands, send this body to `POST /products/_search` on an
index with a numeric `price_cents` field.

```json
{
  "size": 0,
  "aggs": {
    "bands": {"histogram": {"field": "price_cents", "interval": 1000}},
    "summary": {"stats_bucket": {"buckets_path": "bands>_count"}},
    "entries": {"sum_bucket": {"buckets_path": "bands>_count"}},
    "mean": {"avg_bucket": {"buckets_path": "bands>_count"}},
    "quietest": {"min_bucket": {"buckets_path": "bands>_count"}},
    "busiest": {"max_bucket": {"buckets_path": "bands>_count"}}
  }
}
```

All five metrics read the emitted `doc_count` values from the same
[numeric histogram](histogram.md). Query filters apply before bucketing.
Hit pagination does not affect the metrics. A document contributes once to
each price band it occupies, so the sum can exceed the number of matches.

Use `stats_bucket` for one summary of the emitted bands. Its `count`
is the number of bands, including empty intervals. For counts 2, 0 and 2
it returns `{"count":3,"sum":4,"min":0,"max":2,"avg":1.3333333333333333}`.
If no bands are emitted, count and sum are zero. Minimum, maximum and
average are null. The typed prefix is `stats_bucket#`. This calculation
visits the buckets once and uses constant additional space. Count and sum
are exact within the request limits. The average uses binary64 division.

For counts 2, 0 and 2 at keys 0, 1000 and 2000, the sum is 4, the average
is 4/3 and the busiest result is `{"value":2,"keys":["0.0","2000.0"]}`.
Extrema return all tied keys in histogram order. Their strings use decimal
points for whole numbers and scientific notation for nonzero magnitudes
below 0.001 or at least 10,000,000. Use integer minor units to avoid
floating-point boundary and formatting differences.

- Empty intervals contribute zero, including any from `extended_bounds`.
  Intervals excluded by `min_doc_count` do not enter the calculation.
- If the histogram emits no buckets, the sum is zero and the three other individual
  values are null. Both extrema return empty key lists.
- With `?typed_keys=true`, the result prefixes are `simple_value#` for sum
  and average, and `bucket_metric_value#` for minimum and maximum. Keep
  the original histogram name in the request path.

## Count statistics over time

For an index with a date field named `at`, this request summarizes the
emitted calendar months.

```json
{
  "size": 0,
  "aggs": {
    "months": {"date_histogram": {"field": "at", "calendar_interval": "1M"}},
    "summary": {"stats_bucket": {"buckets_path": "months>_count"}},
    "total": {"sum_bucket": {"buckets_path": "months>_count"}},
    "mean": {"avg_bucket": {"buckets_path": "months>_count"}}
  }
}
```

Counts of 2, 0 and 1 return a total of 3 and a mean of 1. Setting
`min_doc_count` to 1 omits the empty month and changes the mean to 1.5.
No emitted buckets give a zero total and a null mean. Each emitted
bucket has equal weight regardless of month length or daylight saving
transitions. One document can count in several months.

All [date histogram](date-histogram.md) field, interval, zone and span
limits apply. With typed keys, the source is `date_histogram#months`
and the outputs are `simple_value#total` and `simple_value#mean`.
The combined result uses `stats_bucket#summary`. For counts 2, 0 and 1
the summary contains count 3, min 0, max 2, sum 3 and average 1.
A time bucket with no documents still contributes to the count unless
excluded by the histogram. Without any buckets, count and sum are zero
and the other three values are null. Use `min_bucket` and `max_bucket`
with the same path to get the lowest and highest counts. Each returns
all tied `key_as_string` labels in bucket order, including the offset
at each boundary. With no buckets the value is null and the key list
is empty. Both use the typed prefix `bucket_metric_value#`.
Child pipelines still require a numeric histogram.

## Sibling limits

The source must be a top-level sibling histogram. Its name must use
1 to 128 ASCII letters, digits, hyphens or underscores. The sole option is
a string `buckets_path` ending in `>_count`. Missing targets, chained
pipelines, scripts, formatting and gap policies are rejected.

The request limit of 16 top-level aggregations includes the source and all
sibling pipelines. Each reduction visits at most 1,024 buckets and performs no
additional index scan.

## Running totals and changes between bands

To return metrics inside each bucket, put them under the numeric histogram.
For example, send this body to `POST /products/_search`.

```json
{
  "size": 0,
  "aggs": {
    "bands": {
      "histogram": {"field": "price_cents", "interval": 1000},
      "aggs": {
        "running": {"cumulative_sum": {"buckets_path": "_count"}},
        "change": {"derivative": {"buckets_path": "_count"}}
      }
    }
  }
}
```

For counts 2, 0 and 2, the running totals are 2, 2 and 4. The first bucket
omits `change` because it has no predecessor. The next two changes are -2
and 2. These are raw differences in count. The interval width does not
scale them. With typed keys the output names are `simple_value#running`
and `derivative#change`.

- Omit `min_doc_count` or set it to zero. Empty buckets count as zero,
  including those added by `extended_bounds`.
- Use `aggs` or `aggregations` with one or both metrics, once each.
  Each accepts only `{"buckets_path":"_count"}`. Child names must use
  1 to 128 ASCII letters, digits, hyphens or underscores. The names
  `key`, `key_as_string` and `doc_count` are reserved.
- Filter and histogram children share a request limit of 16 metrics.
  Repeated child labels count towards the 16 MiB bucket label budget.
  Both metrics share one pass over at most 1,024 buckets per histogram
  without rereading documents.

Behind a [shard router](shards.md#merged-aggregations) the same requests work. The router calculates
over the added counts of all shards.

## Verification

Run `node benchmarks/bucket-pipeline.mjs PORT [SECOND_PORT]` on disposable
loopback servers to compare fixed expectations with and without typed keys.
The probe removes its own randomly named index.

Run `node benchmarks/date-histogram.mjs PORT [SECOND_PORT]` for fixed and
calendar intervals with all five sibling reductions on disposable loopback servers.
