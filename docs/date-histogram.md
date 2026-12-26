# Date histograms in UTC, fixed offsets and named zones

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main, use a top-level `date_histogram` to count documents per time period. Map the field explicitly as `date` before indexing. A string mapped as plain text cannot be aggregated as a date.

For a monthly report using a constant UTC+01:00 offset, send this body to `POST /sales/_search`.

```json
{
  "size": 0,
  "query": {"term": {"region": "NL"}},
  "aggs": {
    "sales_by_month": {
      "date_histogram": {
        "field": "sold_at",
        "calendar_interval": "month",
        "time_zone": "+01:00",
        "min_doc_count": 0
      }
    }
  }
}
```

All matching documents contribute regardless of pagination. Within a bucket each document counts once, even with repeated timestamps. Dates from one document can appear in several buckets. Nulls, missing fields and empty arrays contribute nothing. Buckets are ordered by start time. Each bucket includes a numeric `key` in UTC epoch milliseconds, a local `key_as_string` and a `doc_count`. For example, February starts at `2024-02-01T00:00:00.000+01:00`, which is `2024-01-31T23:00:00.000Z` or `1706742000000` milliseconds. The typed response name is `date_histogram#sales_by_month` with `?typed_keys=true`.

## Intervals and limits

Choose exactly one interval.

- `calendar_interval` accepts minute, hour, day, week, month, quarter or year and their aliases `1m`, `1h`, `1d`, `1w`, `1M`, `1q` or `1y`. Weeks start on Monday. Quarters begin in January, April, July and October.
- `fixed_interval` accepts an integer from 1 through 1,000,000 followed by `ms`, `s`, `m`, `h` or `d`. For example, `15m` groups readings every 15 minutes from local midnight on January 1, 1970. Pre-epoch readings round down. Bucket starts before year 0001 are rejected.

Omit `time_zone` for UTC or supply `UTC` or a signed `±HH:MM` offset from `-18:00` through `+18:00`. Both `-00:00` and `+00:00` produce labels ending in `Z`. The input timestamp determines the instant. The histogram offset determines the local clock used for rounding and labeling. For example, at `+05:30`, a local day starts at 18:30 UTC on the preceding day.

A numeric offset stays constant across the report. The separate `offset` option, custom formats and bounds are unsupported. [Metrics per period](bucket-metrics.md) are accepted as children.

## Local days with daylight saving time

For `calendar_interval` set to `day` or `1d`, `time_zone` also accepts five exact IANA names. Choose `Europe/Amsterdam`, `Europe/Brussels`, `Europe/Berlin`, `Europe/London` or `America/New_York`.

```json
{
  "size": 0,
  "aggs": {
    "daily": {
      "date_histogram": {
        "field": "sold_at",
        "calendar_interval": "day",
        "time_zone": "Europe/Amsterdam"
      }
    }
  }
}
```

Local March 31, 2024 in Amsterdam starts at `2024-03-31T00:00:00.000+01:00`. April 1 starts at `2024-04-01T00:00:00.000+02:00`, 23 elapsed hours later. In autumn a local day can span 25 hours. Both occurrences of the repeated hour fall in the same bucket. A document containing both timestamps counts once that day. A zero offset is labeled `Z`.

Every matched timestamp must fall in local years 1970 through 2099, even when `min_doc_count` hides the bucket. Other names, abbreviations, fixed intervals and other calendar units are rejected for named zones. This scope avoids skipped civil dates and ambiguous or missing midnights. For example, Pacific/Apia skipped December 30, 2011.

The locked build uses Jiff with bundled IANA data (2026f). It does not consult the host clock settings or download zone files. Future rules can change. Refresh the lockfile, check notices, rerun the comparison and rebuild before relying on changed rules.

## Core API and budgets

Rust callers can use `MetricKind::DateHistogramOffset` with `offset_minutes` from -1080 through 1080. Existing `MetricKind::DateHistogram` requests retain UTC behavior. For local days use `MetricKind::DateHistogramNamedDay { zone: DayZone::Amsterdam, min_doc_count: 0 }`. Exhaustive Rust enum matches need an additional arm.

By default, empty buckets appear between the first and last populated bucket. An empty set produces no buckets. Use `min_doc_count` from 0 through 9223372036854775807 to omit buckets below a threshold. The span may cover at most 1,024 positions before threshold filtering. Narrow the date range or increase the interval if a request exceeds the limit.

The aggregation shares the existing 100,000 matching document limit and 64,000,000-byte work budget with other aggregations. Each date value processed costs eight bytes per histogram. RustSearch returns an error on overflow instead of partial totals.

## Reproduce

Run `node benchmarks/date-histogram.mjs 19264 19263` against two disposable local servers. Each run creates and removes a random index. The 48 cases check UTC keys, fixed-offset labels and counts for arrays, leap day, pre-epoch values, local midnight, week and year boundaries, empty results, filtering and pagination. They cover spring and autumn transitions in all five named zones and an empty bucket across a transition. Three invalid offsets must return HTTP 400. Separate Rust tests cover cancellation, nanosecond boundaries, unsupported options and the span limit.

Run `cargo test --locked -p rustsearch-core --lib every_named_midnight_round_trips -- --ignored` to check midnight and its preceding millisecond on every supported date in all five zones.
