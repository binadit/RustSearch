# Measure mixed document reads and write visibility

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use this optional main-branch benchmark on a disposable development machine.
It starts both engines itself, one at a time, and accepts no server address
or existing data path. See the [million-product runner](million.md) for
prerequisites and process isolation. Use Node.js 22.13 or newer, a trusted
OpenSearch 3.9.0 distribution, JDK 21, `nice`, `ps` and a RustSearch release
build from the same revision. The benchmark binds temporary unauthenticated
listeners to loopback. Do not run against production data.

```sh
export OPENSEARCH_DIST=/path/to/unpacked/opensearch-3.9.0
export OPENSEARCH_JAVA_HOME=/path/to/jdk-21
cargo build --locked --release -p rustsearch-server
nice -n 10 node benchmarks/million.mjs --mixed --smoke > mixed-smoke.jsonl
```

For the larger workload, run
`nice -n 10 node benchmarks/million.mjs --mixed 10000 > mixed.jsonl`.
These are the only accepted mixed sizes. Do not run competing benchmarks
when interpreting latency. Keep the revision, environment, raw JSON lines,
exit status and machine specifications together.

## Workload

Three repetitions start fresh processes and data directories for each
engine. RustSearch runs first in rounds one and three. OpenSearch runs
first in round two. Every import must have the same SHA-256 over its bulk
payloads. The smoke run imports 80 documents. The larger run imports 10,000.
Each domain accounts for a quarter of the documents.

| Domain | Original JSON bytes per document | Example data |
| --- | ---: | --- |
| Product | 512 | EAN, price in cents and description |
| Ticket | 2,048 | Priority, open status and issue description |
| Book | 8,192 | Author, page count and excerpt |
| Sensor | 256 | Station, temperature and observation note |

A repeated domain-specific phrase pads each synthetic document. Compression
ratios and text relevance are not representative of a customer corpus.
Each bulk request inserts 80 rows with explicit mappings and `refresh=true`.
Build time includes index creation, generation, hashing, upload and an exact
count check. It excludes process startup and shutdown. It does not include
a separate flush.

Each repetition has two equal serial read phases around eight mutations.
There are 40 logical reads in smoke mode and 400 in the larger mode.

- 60% `search` uses text matching, category and range filters, and a
  three-hit result sorted by sequence.
- 15% `search_then_get` adds a keyword aggregation and fetches the first
  result by ID. Both HTTP calls contribute to the one measured operation.
- 25% `get` fetches one document by ID.

The benchmark validates exact totals, result IDs, ordered sources,
aggregation counts and individual lookups against independently constructed
expectations. It updates one record per domain and deletes a different
record per domain. For each change it verifies the old value immediately
before writing. It times the acknowledgement separately from the delay
until an exact search by code first returns the expected new state.
The first probe starts immediately after acknowledgement, then waits 25 ms
between outstanding observations for at most ten seconds. These polling
times are upper bounds that include the probes themselves. There is no
explicit refresh on these writes. A stale result must still equal the
previous value. Unexpected states or timeouts fail the run. A final count
and four lookups confirm the remaining records and updated values.

## Interpret the output

- The `mixed` row carries raw millisecond samples, visibility probe counts,
  and nearest-rank p50, p95 and p99 by operation and document kind. Timings
  include client-side JSON work and response validation. Read throughput
  covers both serial read phases only. There are no concurrent writes.
- Compare the `by_operation.search.p95_ms` values across repetitions with
  the 80 ms search target. Smoke results check execution only. With just
  one mutation of each kind per repetition, its individual percentiles are
  a single observation. Even the larger run cannot establish write tails.
- Errors include incorrect results. A failed measured operation emits a
  failure row and stops the benchmark. Setup and verification failures also
  exit nonzero. Discard incomplete runs. There are no request retries.
- `server_cpu_s` is cumulative server process CPU time from `ps`, including
  startup through final verification. Resolution is platform dependent.
  `resources` reports sampled peak server and client RSS in bytes, minimum
  observed host memory percentage and logical data size after shutdown.
  Samples can miss short spikes. The client persists between repetitions.
- The runner retains the disk headroom check, 4 GiB stopped data limit,
  15% host memory floor, 1 GiB client and 4 GiB server RSS checks. They
  are sampled safeguards. The operating system's file cache is not cleared.

## Recompute the serial comparison

From the repository root, use a complete, trusted JSONL file from one
invocation. The first command checks the six runs and emits a JSON
summary with the raw SHA-256. The second runs the same check plus nine
negative fixtures. Both accept the smoke and full profiles.

```sh
node benchmarks/mixed-report.mjs < mixed.jsonl
node benchmarks/mixed-report-test.mjs mixed.jsonl
```

The check requires 24 rows, identical bulk digests, the expected engine
order, sample counts, positive resource measurements, consistent read
and import rates, and zero failed samples. It recomputes nearest-rank
percentiles per operation and across reads. It rejects incomplete runs.
A rejected report is a reason to inspect the raw log. Keep failed runs
when evaluating rollout risk. This verifier cannot independently measure
resources or establish the authenticity of supplied evidence.

## Recorded 10,000-document comparison, 16 December 2026

This historical run used the benchmark scripts at `90ad305`. The two
engines reported RustSearch 0.2.0-beta.1+main and OpenSearch 3.9.0.
The binary digest below identifies the RustSearch build. The log does
not establish an exact binary source revision, dedicated CPU allocation
or cold storage. This is a local serial comparison with synthetic data.
It does not establish current release performance.

- RustSearch binary SHA-256 `a10ae3279394ef60e02587ddbd321e8f050137f43ecc185985afe3730b55ea38`
- Raw JSONL SHA-256 `5ef27cc127e9b1c3af4abb9761bf2a9087485dc5c37fc2d996363fff345e167d`
- Bulk SHA-256 in all six imports `563e9b3c8cb64853333f4c073b59b1a7fd76068c4c518aefe4f25a5c39f8bc49`

Each row had 240 searches, 60 search-then-get operations and 100 lookups.
The combined read error rate was 0/400 in every row. Each row also
passed four updates and four deletes, with 9,996 live documents at the
end. The table follows execution order. Search percentiles below are
milliseconds for the 240 searches only. Throughput covers all 400 reads.

| Engine | Round | p50 | p95 | p99 | Reads/s | Build s | CPU s | Server peak MiB | Client peak MiB | Stopped MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| RustSearch | 1 | 1.90 | 3.05 | 9.15 | 437.13 | 20.95 | 2.09 | 66.73 | 164.67 | 2.86 |
| OpenSearch | 1 | 3.70 | 5.93 | 12.79 | 240.19 | 9.82 | 19.09 | 1337.83 | 185.09 | 2.56 |
| OpenSearch | 2 | 3.38 | 4.14 | 5.36 | 274.45 | 8.37 | 18.28 | 1336.27 | 181.44 | 2.53 |
| RustSearch | 2 | 1.75 | 2.03 | 2.27 | 516.16 | 30.40 | 2.44 | 67.48 | 185.28 | 2.86 |
| RustSearch | 3 | 1.76 | 3.43 | 4.12 | 452.72 | 34.74 | 3.18 | 65.08 | 188.80 | 2.86 |
| OpenSearch | 3 | 3.32 | 4.23 | 5.18 | 277.34 | 25.43 | 20.77 | 1335.97 | 195.73 | 2.54 |

Each entry below is the maximum of four observations in milliseconds
(the nearest-rank p95 for this tiny sample). Visibility starts at
acknowledgement. Different requests may produce the maxima. Do not add
these columns to infer end-to-end latency.

| Engine | Round | Update ack | Delete ack | Update visible | Delete visible |
| --- | ---: | ---: | ---: | ---: | ---: |
| RustSearch | 1 | 208.87 | 65.47 | 2.30 | 2.36 |
| OpenSearch | 1 | 34.28 | 57.28 | 1505.54 | 1000.00 |
| OpenSearch | 2 | 35.04 | 31.68 | 1104.88 | 1021.21 |
| RustSearch | 2 | 205.54 | 63.59 | 2.03 | 1.90 |
| RustSearch | 3 | 440.11 | 162.29 | 2.17 | 2.65 |
| OpenSearch | 3 | 61.77 | 55.26 | 1687.26 | 1320.19 |

Both engines stayed below the 80 ms search p95 target in all three
rounds. RustSearch took longer to build and acknowledge updates in each
round. Its post-acknowledgement visibility delay was shorter. Recheck
write latency, import costs and the intended concurrency before rollout.

## Gate a local rollout

Before measuring the candidate, select a trusted successful baseline and
record its raw SHA-256 independently. Record the source commit, binary
digest, runner digest, machine, operating system, CPU and memory limits,
JDK, engine versions and launch commands for **both** builds. Retain the
raw logs and exit statuses. Only compare successful full runs on the same
hardware and runner with equivalent load and configuration. Missing
provenance or a failed process must stop the rollout before comparison.
A release label alone cannot identify a build.

```sh
# BASELINE_SHA256 comes from the approved run record.
node benchmarks/mixed-report.mjs --compare baseline.jsonl "$BASELINE_SHA256" \
  < candidate.jsonl > decision.json || exit 1
```

The example treats every nonzero exit as a stop. The verifier checks the
baseline digest, matching bulk hash, full 10,000-document profile, fixed
order and operation counts, OpenSearch 3.9.0 reference and consistent
version labels within each engine run. It refuses to compare a report with
itself. It cannot verify machine conditions, build identity or whether two
measurements were truly independent.

- Exit 1 stops on incomplete or inconsistent evidence, including any
  reported error in either engine. No decision JSON is emitted.
- Exit 2 stops if any candidate RustSearch search p95 exceeds 80 ms, or
  if any one operation has higher RustSearch p95 in at least two of the
  three matched rounds. This includes both acknowledgement and visibility.
- Exit 0 means these local checks passed. Keep the decision JSON, including
  both digests, affected rounds and repeated regressions. Deploy separately.

This conservative rule has no noise tolerance. Synthetic gate fixtures
exercise the exact 80 ms boundary, one slower round versus two, a bad
baseline digest, mismatched data and errors. A failed gate needs review
and a fresh comparison under controlled conditions. The historical table
above is one run across two engines. It supplies no before/after release
decision on its own.
