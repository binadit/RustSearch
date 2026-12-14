# Compare two ways of collecting scored OR matches

RustSearch is designed as an alternative to OpenSearch for local full-text search.

This local example checks whether cooperative cancellation materially changes
the cost of a broad, scored query with an exact count and a small result page.
It compares `Index::search` (Tantivy search) and `Index::search_checked`
(RustSearch's cooperative segment loop, cancellation always false). Both
use Count and the same top-hit collector ordered by descending score and
ascending ID. The comparison includes query compilation and fetching the
winning sources. It does not isolate a single callback or scoring instruction.

## Reproduce

From the repository root, with the locked dependencies available locally:

```sh
CARGO_BUILD_JOBS=1 RAYON_NUM_THREADS=1 nice -n 10 cargo run --locked --offline \
  --release -p rustsearch-core --example scored_disjunction > scored-disjunction.jsonl
```

Check the exit status before interpreting output. The example creates a
temporary index, issues no network requests and removes the index on exit.
The first JSON line reports the reader layout. Each of the next 36 lines
contains one collector's chronological `latency_ns` samples, nearest-rank
percentiles and serial throughput (calls divided by summed call time).
`first_checked` identifies the first collector for sample zero. The order
reverses with each pair and also with each round. Align the two arrays by
round, term count, k and sample index. Setup, request preparation, result
checks, JSON reporting and warm-up calls are outside the timed samples.

## Workload and checks

- The 100,000 variants, five fields, EAN check digits and 20 batches of
  5,000 mirror the `RUSTSEARCH_TOP_K` case in `benchmarks/load.mjs`.
  Only one search is in flight. All calls use the same local index.
- The OR match on `name` combines `werkschoen` with one or seven rare series
  terms. Series numbers are `(i * 7919 + j * 137) % 1000`, starting at
  zero for both the query number i and the rare term number j.
  Every product matches. Each rare series has 100 equally ranked variants.
- Each of three rounds covers both widths and k of 1, 3 and 10. Each
  combination starts with 20 warm-up pairs followed by 100 measured pairs.
  Both paths must return all 100,000 matches in the total and exactly k
  hits. The example independently constructs the expected lexicographic
  top IDs from the rare series. It also checks matching sources and
  bit-identical, positive finite scores. Any disagreement stops the run.

## Local observation

One Apple M4 Pro run on macOS arm64 with Rust 1.98.1 in release mode
used six segments of 40,000, 40,000 and four times 5,000 live rows.
The table pools all three rounds (300 timed calls per row).

| Terms | k | API | p50 ms | p95 ms | p99 ms | Queries/s |
| ---: | ---: | :--- | ---: | ---: | ---: | ---: |
| 2 | 1 | `search` | 0.881 | 0.952 | 0.983 | 1133.7 |
| 2 | 1 | `search_checked` | 0.878 | 0.953 | 1.006 | 1136.4 |
| 2 | 3 | `search` | 0.892 | 0.975 | 1.153 | 1110.2 |
| 2 | 3 | `search_checked` | 0.884 | 0.967 | 1.162 | 1121.0 |
| 2 | 10 | `search` | 0.928 | 1.007 | 1.059 | 1072.5 |
| 2 | 10 | `search_checked` | 0.921 | 1.010 | 1.045 | 1081.0 |
| 8 | 1 | `search` | 0.834 | 0.939 | 0.994 | 1186.7 |
| 8 | 1 | `search_checked` | 0.831 | 0.942 | 0.996 | 1192.1 |
| 8 | 3 | `search` | 0.861 | 1.010 | 1.134 | 1138.4 |
| 8 | 3 | `search_checked` | 0.862 | 1.006 | 1.119 | 1140.3 |
| 8 | 10 | `search` | 0.931 | 1.095 | 1.125 | 1057.9 |
| 8 | 10 | `search_checked` | 0.931 | 1.092 | 1.131 | 1057.1 |

Serial throughput differed by less than 1% in each pair. The measurements
give no reason to disable cancellation for these queries. This warm,
synthetic run on a shared machine does not establish a general performance
guarantee. Different segment layouts, sparse terms, deletes, concurrent
writers, cache misses and real cancellation can change the result. For
HTTP latency and concurrency, run the separate load probe.
