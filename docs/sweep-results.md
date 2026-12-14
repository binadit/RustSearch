# Product concurrency measurements

RustSearch is designed as an alternative to OpenSearch for local full-text search.

## Conditions

On 14 December 2026 the [product benchmark](million.md#optional-concurrency-sweep)
ran first with 100,000 products and then with 1,000,000. Each size used
disposable RustSearch and OpenSearch instances in sequence on one Apple
M4 Pro host with 64 GiB of RAM and macOS 27.0.1 arm64. RustSearch ran first.
OpenSearch 3.9.0 used OpenJDK 21.0.13, a 1 GiB heap, two JVM-visible
processors, one primary and zero replicas. RustSearch used its release
build with the normal server admission settings. Both ran at reduced
scheduling priority. CPU allocation was not normalized between engines.

For each engine and size, a fresh process opened the imported index.
After 150 sequential warm-up requests, three rounds tested all six worker
counts. Round two used descending order. Each level repeated the same
1,500 requests with equal shares of EAN, series match, color and size
filtering, price sort and color aggregation. This is a closed-loop test.
Each worker verifies a response before sending its next request.

Rows pool 4,500 measured attempts. Percentiles use nearest ranks on
successful client latencies, including loopback and JSON parsing.
The p95 range shows the lowest and highest individual round p95.
Throughput divides all verified successes by the three combined run
durations, including client verification. HTTP 429 counts are separate.
No requests were retried. Warm-up calls are excluded.

## Reproduction

Follow the [build and environment setup](million.md#reproduce), then run
these commands separately. Retain the output from each successful run.

```sh
nice -n 10 node benchmarks/million.mjs --concurrency 100000 > results-100000.jsonl
nice -n 10 node benchmarks/million.mjs --concurrency 1000000 > results-1000000.jsonl
```

Local SHA-256 identifiers for this run:

- RustSearch 0.2.0-beta.1+main binary `25d51d08505b6da0e84fc9cd56f9bd21657364d3a2cd688844a7631af2e29010`
- Runner `324cbdd7ef626e2b5a7477b662cdb258ef67a470c841129e8b50ea09d2d973f7`

The deterministic input hashes should match for the same size. Result
hashes identify this run only. Timings and compiled binaries may differ.

## 100,000 products

| Engine | Workers | p50 ms | p95 ms | p99 ms | p95 range ms | Successful queries/s | HTTP 429 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| RustSearch | 1 | 1.54 | 2.23 | 2.89 | 2.08-2.30 | 618.9 | 0 |
| RustSearch | 10 | 1.95 | 2.80 | 4.01 | 2.59-2.96 | 5,238.4 | 0 |
| RustSearch | 25 | 1.86 | 4.29 | 5.87 | 4.23-4.41 | 11,735.8 | 0 |
| RustSearch | 50 | 3.73 | 7.47 | 9.25 | 6.65-8.84 | 11,964.3 | 0 |
| RustSearch | 100 | 7.81 | 14.68 | 16.41 | 12.47-15.05 | 11,408.6 | 0 |
| RustSearch | 150 | 11.30 | 22.25 | 24.93 | 20.82-24.09 | 11,113.5 | 0 |
| OpenSearch | 1 | 1.95 | 3.26 | 3.79 | 2.09-3.62 | 471.9 | 0 |
| OpenSearch | 10 | 2.27 | 3.51 | 5.40 | 3.09-3.79 | 4,428.2 | 0 |
| OpenSearch | 25 | 2.49 | 5.04 | 5.80 | 4.59-5.38 | 8,902.9 | 0 |
| OpenSearch | 50 | 4.89 | 9.09 | 12.89 | 7.98-10.58 | 9,012.0 | 0 |
| OpenSearch | 100 | 10.80 | 15.47 | 20.08 | 13.22-17.29 | 8,842.2 | 0 |
| OpenSearch | 150 | 16.27 | 21.78 | 24.93 | 17.89-24.27 | 8,829.9 | 0 |

Both engines received the same 11,937,890 bytes of bulk input.

- Input SHA-256 `52b555290621bdef2bbcaa08792e8dc22db9093551eea2e6489bbc5b89b99fdd`
- Result JSONL SHA-256 `2f822219acc410cb7b47f2154bf4b2de1e6f3171ccf5bce5c681ce1630cf43fa`

## 1,000,000 products

| Engine | Workers | p50 ms | p95 ms | p99 ms | p95 range ms | Successful queries/s | HTTP 429 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| RustSearch | 1 | 1.60 | 2.47 | 3.11 | 2.20-2.59 | 581.5 | 0 |
| RustSearch | 10 | 1.98 | 2.83 | 4.12 | 2.67-2.96 | 5,176.9 | 0 |
| RustSearch | 25 | 1.82 | 4.55 | 10.38 | 3.52-8.22 | 11,193.6 | 0 |
| RustSearch | 50 | 3.81 | 7.20 | 8.93 | 6.58-8.25 | 12,094.9 | 0 |
| RustSearch | 100 | 7.71 | 13.78 | 15.40 | 12.06-14.59 | 11,862.5 | 0 |
| RustSearch | 150 | 11.21 | 20.68 | 23.35 | 19.87-21.85 | 11,547.0 | 0 |
| OpenSearch | 1 | 1.93 | 3.39 | 3.91 | 2.14-3.76 | 466.3 | 0 |
| OpenSearch | 10 | 2.35 | 3.68 | 5.01 | 2.97-3.83 | 4,258.7 | 0 |
| OpenSearch | 25 | 2.63 | 5.19 | 13.79 | 4.89-5.61 | 8,039.6 | 0 |
| OpenSearch | 50 | 5.09 | 8.35 | 9.26 | 7.81-8.44 | 8,992.8 | 0 |
| OpenSearch | 100 | 11.14 | 19.16 | 24.45 | 16.76-21.39 | 8,174.8 | 0 |
| OpenSearch | 150 | 16.59 | 21.29 | 27.57 | 18.36-24.11 | 8,734.2 | 0 |

Both engines received the same 121,377,890 bytes of bulk input.

- Input SHA-256 `0c38467d9c5d354abb7a06937e4886940ed15d4eb5845112d61664b66a61ac78`
- Result JSONL SHA-256 `1b8b69a9802f9727f7f7770d35f9f0e4bb7e0cc13c31af3d190219d37b031239`

## Interpretation

Both benchmark processes exited successfully. All 108,000 measured
requests returned verified results. There were no HTTP 429 responses.
The two inputs were checked for identical bytes per size across engines.
The 92 output records were independently checked for completeness, round
order, counts, latency percentiles, throughput and rejection accounting.

The highest measured throughput for each engine and size occurred at
50 workers. At one million products this was about 12,095 successful
queries/s on RustSearch and 8,993 on OpenSearch. Going from 50 to 150
workers increased p95 from 7.20 to 20.68 ms on RustSearch and from
8.35 to 21.29 ms on OpenSearch. At 100,000 products and 150 workers,
OpenSearch had the slightly lower pooled p95 despite lower throughput.
Several round ranges overlap.

The test mixes short, selective catalogue requests. It repeats inputs
in a single process per engine and size, allowing caching and JVM warm-up.
Individual high-concurrency passes are short. Host scheduling, client
overhead, CPU settings and test order can affect these observations.
Avoid using these figures to size a production system without sustained
tests on its own workload, including broad queries and concurrent writes.
