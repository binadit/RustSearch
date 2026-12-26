# Numeric histograms on main

RustSearch is designed as an alternative to OpenSearch for local full-text search.

For a store with a `long` field `price_cents` and a `keyword` field `brand`,
send this body to `POST /products/_search` to count products in ten-euro bands.
Use a read grant for that index.

```json
{
  "size": 0,
  "query": {"term": {"brand": "Acme"}},
  "aggs": {
    "prices": {
      "histogram": {
        "field": "price_cents",
        "interval": 1000,
        "extended_bounds": {"min": 0, "max": 3000}
      }
    }
  }
}
```

Read `aggregations.prices.buckets` in ascending key order. With
`?typed_keys=true`, the result name is `histogram#prices`. Each bucket has
a numeric `key` and an integer `doc_count`. The bucket starting at 1000
includes 1000 and excludes 2000. A price of -1 goes into the bucket at -1000.
Every matching document counts once per bucket, even with repeated or
unsorted array values. One document can contribute to multiple buckets.
Missing fields, nulls and empty arrays contribute nothing. All matches are
counted before pagination, with no sampling.

## Limits

- Top-level histograms over mapped `long` or `double` fields only. Use a
  finite positive numeric `interval`. The default `min_doc_count` is zero,
  including gaps between observed buckets. Use a positive integer to omit
  buckets below that document count.
- Optional `extended_bounds` requires both `min` and `max` with `min <= max`
  and a zero minimum count. Both endpoints round down to bucket keys and
  extend the observed range. Values outside those bounds still count. With
  no matching values the result is empty unless bounds supply a range.
- At most 1,024 consecutive bucket positions per histogram, including gaps
  even if filtered by minimum count. The existing per-query limits apply:
  16 top-level aggregations, 100,000 matching documents and a shared
  aggregation budget of 64,000,000 bytes. Each histogram charges eight
  bytes per numeric value visited. Exceeding a limit produces HTTP 400.
- Bucket keys use binary64 arithmetic: `floor(value / interval) * interval`.
  Prefer integer minor units for money. Decimal intervals can round near
  boundaries. Long values and integer interval or bound literals outside
  ±(2^53 - 1) are rejected. Absolute bucket ordinals must be below 2^52.
  Division underflow to zero and nonfinite keys are rejected.
- No date histograms, time zones, offsets, hard bounds, keyed output,
  scripts or custom ordering. The supported children are
  [running totals and changes](bucket-pipeline.md) over bucket counts, or
  [metrics](bucket-metrics.md) on the documents of each bucket.

Run `node benchmarks/histogram.mjs RUST_PORT REFERENCE_PORT` on disposable
loopback servers. The fixture checks ten expected results and two invalid
intervals per engine, including filtered pages, arrays, negative boundaries,
empty values and extended bounds. It creates and removes a random index.
