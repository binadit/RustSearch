# UTC date histograms

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main, use a top-level `date_histogram` to count documents per time period. Map the field explicitly as `date` before indexing. A string mapped as plain text cannot be aggregated as a date.

For a monthly report, send this body to `POST /sales/_search`.

```json
{
  "size": 0,
  "query": {"term": {"region": "NL"}},
  "aggs": {
    "sales_by_month": {
      "date_histogram": {
        "field": "sold_at",
        "calendar_interval": "month",
        "time_zone": "UTC",
        "min_doc_count": 0
      }
    }
  }
}
```

All matching documents contribute regardless of pagination. Within a bucket each document counts once, even with repeated timestamps. Dates from one document can appear in several buckets. Nulls, missing fields and empty arrays contribute nothing. Buckets are ordered by start time. Each includes the UTC start as `key` in epoch milliseconds, `key_as_string` such as `2024-02-01T00:00:00.000Z`, and `doc_count`. The typed response name is `date_histogram#sales_by_month` with `?typed_keys=true`.

## Intervals and limits

Choose exactly one interval.

- `calendar_interval` accepts minute, hour, day, week, month, quarter or year and their aliases `1m`, `1h`, `1d`, `1w`, `1M`, `1q` or `1y`. Weeks start on Monday. Quarters begin in January, April, July and October.
- `fixed_interval` accepts an integer from 1 through 1,000,000 followed by `ms`, `s`, `m`, `h` or `d`. For example, `15m` groups readings every 15 minutes from the Unix epoch. Pre-epoch readings round down. Bucket starts before year 0001 are rejected.

All rounding uses UTC. An input timestamp with an offset is converted to UTC before grouping. Omit `time_zone` or specify `UTC` or `+00:00`. Other time zones, custom formats, offsets, bounds and child aggregations are unsupported.

By default, empty buckets appear between the first and last populated bucket. An empty set produces no buckets. Use `min_doc_count` from 0 through 9223372036854775807 to omit buckets below a threshold. The span may cover at most 1,024 positions before threshold filtering. Narrow the date range or increase the interval if a request exceeds the limit.

The aggregation shares the existing 100,000 matching document limit and 64,000,000-byte work budget with other aggregations. Each date value processed costs eight bytes per histogram. RustSearch returns an error on overflow instead of partial totals.

## Reproduce

Run `node benchmarks/date-histogram.mjs 19264 19263` against two disposable local servers. Each run creates and removes a random index. The 15 cases check UTC keys, labels and counts for arrays, leap day, pre-epoch values, week and year boundaries, empty results, filtering and pagination. Separate Rust tests cover cancellation, nanosecond boundaries, unsupported options and the span limit.
