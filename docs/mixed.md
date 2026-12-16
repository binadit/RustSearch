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
