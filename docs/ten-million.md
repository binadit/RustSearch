# Ten million products on one development host

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Both engines served all 29,000 measured requests and 150 warmup requests without an error or HTTP 429. OpenSearch imported and rebuilt the corpus faster and used less disk. RustSearch had lower sampled server RSS. At 150 workers RustSearch served more requests per second, while OpenSearch had a slightly lower p95. These are observations from two separate sessions with unequal CPU settings. Do not extrapolate to production capacity.

## Workload and limits

Use the [ten-million runner](million.md#optional-ten-million-run). Each pass streams 2,000 batches of 5,000 synthetic products. The four input streams had the same byte count (1,233,777,890) and SHA-256 (`d86e8629cde0c8aebee92774d0147a118293369cd6de9cad9a2736a2b9b9ce49`). Rebuild means a new empty directory and a fresh import. Each engine ran one import and one rebuild.

| Measurement | RustSearch | OpenSearch |
| --- | ---: | ---: |
| Import seconds | 495.957 | 278.633 |
| Rebuild seconds | 583.502 | 268.779 |
| Import directory bytes after stop | 582450857 | 467044125 |
| Rebuild directory bytes after stop | 584311797 | 468979123 |
| Server peak RSS bytes sampled | 741949440 | 1460666368 |
| Client peak RSS bytes sampled | 343490560 | 343621632 |
| Minimum available host memory (%) | 48 | 46 |
| Process restart ms | 153.799 | 8333.553 |

## Request timing

Times are client milliseconds. The first 500 requests followed a process restart with uncontrolled disk caches. Warm serial measurements used three passes of 500 requests. After 150 separate warmup requests the concurrency sweep ran three rounds of 1,500 requests at each worker count. Each round covers EAN, match, filter, sort and facet queries in equal shares. Each column reports the median of the three per-round values, except for the single first pass. Latency percentiles use nearest rank within a round. Throughput divides successes by elapsed seconds within that round.

| Engine | Pass or workers | p50 ms | p95 ms | p99 ms | Requests/s |
| --- | --- | ---: | ---: | ---: | ---: |
| RustSearch | first | 1.868 | 2.114 | 2.234 | 534.772 |
| RustSearch | warm | 1.772 | 1.942 | 2.015 | 570.613 |
| RustSearch | 1 | 1.785 | 1.977 | 2.210 | 561.330 |
| RustSearch | 10 | 1.806 | 3.124 | 3.868 | 5336.436 |
| RustSearch | 25 | 2.216 | 4.629 | 5.592 | 10070.739 |
| RustSearch | 50 | 3.965 | 7.327 | 8.592 | 11850.611 |
| RustSearch | 100 | 8.600 | 14.734 | 17.350 | 10674.368 |
| RustSearch | 150 | 12.707 | 22.675 | 25.439 | 10554.186 |
| OpenSearch | first | 3.762 | 5.135 | 10.124 | 249.071 |
| OpenSearch | warm | 2.602 | 3.436 | 5.652 | 365.919 |
| OpenSearch | 1 | 2.000 | 2.694 | 5.213 | 470.305 |
| OpenSearch | 10 | 2.509 | 4.967 | 9.202 | 3614.455 |
| OpenSearch | 25 | 2.422 | 5.282 | 6.968 | 9089.291 |
| OpenSearch | 50 | 5.292 | 10.070 | 12.151 | 8409.869 |
| OpenSearch | 100 | 11.453 | 17.867 | 19.328 | 8040.336 |
| OpenSearch | 150 | 17.366 | 21.751 | 25.859 | 8647.286 |

## Provenance

The ARM64 Mac was shared with other work. OpenSearch 3.9.0 used a 1 GiB heap and two JVM-visible processors. RustSearch ran with RAYON_NUM_THREADS=1 and no CPU quota. The runner sampled RSS and stopped at a 4 GiB server or 1 GiB client limit, below 15% available host memory or at the 4 GiB data-directory limit per build. Sampling can miss peaks. No equal CPU quota, cold disk, 50 million product or 1,000 worker result is claimed.

The December 14, 2026 run completed RustSearch before an operator pause interrupted the OpenSearch import. The December 16 run started OpenSearch from zero. The only runner edit for that retry selected OpenSearch alone. The table excludes the interrupted import. To repeat the workload, build RustSearch at `0fabe8d`, use the runner from `7155da8` and follow the linked setup. A complete uninterrupted run produces both sets of rows in one file.

| Artifact | SHA-256 |
| --- | --- |
| RustSearch binary | `25d51d08505b6da0e84fc9cd56f9bd21657364d3a2cd688844a7631af2e29010` |
| Original runner | `cb388d36a3a41499882637451c2aa77ae686e278d7bdfa642c34aab5a6f6897c` |
| OpenSearch-only runner | `22782eedf9739d652e3c9abaca98f7b4740f1e9079ae5050958f34c3be852244` |
| RustSearch JSONL | `7eaac404733ea316cf856a65649f754df7c1f7c66a6d91d09d2beaad63bdc292` |
| OpenSearch JSONL | `ecb502074eceb9dea260bf6980b30ee6c71b411495988f367538b0eba4312378` |
