# A sequential million-product comparison

RustSearch is designed as an alternative to OpenSearch for local full-text search.

This local benchmark runs RustSearch and OpenSearch one at a time on the same
host. Use a disposable development machine with Node.js 22.13+, a Rust
toolchain, JDK 21, `nice` and a trusted unpacked OpenSearch 3.9.0 distribution.
Do not use a production installation. The script runs local executables and
starts temporary unauthenticated loopback listeners. It accepts no server
address or existing data path.

## Reproduce

From the checkout root, with Cargo dependencies cached locally:

```sh
export OPENSEARCH_DIST=/path/to/unpacked/opensearch-3.9.0
export OPENSEARCH_JAVA_HOME=/path/to/jdk-21
CARGO_BUILD_JOBS=2 nice -n 10 cargo build --locked --offline --release -p rustsearch-server
nice -n 10 node benchmarks/million.mjs --smoke > smoke.jsonl
nice -n 10 node benchmarks/million.mjs > million.jsonl
```

Check exit status before using results. The smoke test uses 10,000 products
and 25 queries per pass. The full run uses 1,000,000 products and 500 queries
per pass. Progress goes to stderr. JSON lines on stdout include raw successful
response times in milliseconds. Errors include incorrect results. Any failed
pass stops the run and five errors abort it early.

The runner creates a private directory under the OS temporary directory.
Only `bin`, `lib`, `agent` and `modules` are copied from the OpenSearch
distribution. It supplies its own settings, logs, temporary files, empty
plugins directory and data roots. OpenSearch uses one primary, no replicas,
single-node discovery, a 1 GiB heap and two JVM-visible processors. Both
servers run at reduced scheduling priority, one request at a time. This
does not impose a strict CPU quota or provide exclusive use of hardware.

Checks before startup, each batch and each query pass require over 25 GiB
of available space beyond 10% of the filesystem's total size. OpenSearch
disk thresholds are unchanged. A periodic 4 GiB data-directory check runs
every ten batches and again after the writer exits. These checks are
sampled safeguards, not filesystem quotas. The runner stops each child,
then removes only its own temporary data. A forced kill may leave temporary
files. No system cache is evicted.

## What is measured

- One deterministic generator extends the 100,000-variant load probe to
  10,000 series of 100 variants. Each product has a name, EAN with check
  digit, size, color and price. All four builds must have the same SHA-256
  across the exact bulk request bodies. No prebuilt input file is required.
- Each fresh build times index creation through an exact count check and
  explicit flush. This includes generation, hashing, HTTP, response parsing
  and validation. Bulk time covers just the 200 sequential 5,000-document
  bulk calls, each with `refresh=true`, including HTTP and JSON parsing.
  Startup is measured separately. Rebuild means replay into fresh empty
  storage. It does not measure live reindexing or an alias swap.
- Stopped data size sums file lengths under the engine's data root after
  shutdown, excluding the executable and logs. A separate inventory after
  queries records the engine-reported searchable segment count and bytes.
  These logical measures differ from allocated filesystem blocks and peak
  temporary disk use.
- The first pass follows a full process restart after import. Only readiness
  checks precede it. The first request starts with a cold process query
  path. Later requests in that pass progressively warm the engine. The
  operating system may cache recently written pages throughout. This is
  not a disk-cold test. Three warm passes repeat the identical sequence
  with native caches and JVM compilation enabled.
- Each pass cycles equally through EAN lookup, full-text series match,
  series plus exact color and size, filtered price sort and color terms
  aggregation. The fixture verifies exact totals, returned sources, ID
  uniqueness, sort values and bucket counts where applicable. Equal-score
  series hits need not have identical IDs between engines.
- Percentiles use nearest ranks on successful HTTP requests including
  JSON serialization and parsing. Throughput divides verified successes
  by elapsed wall time including client checks. These are single-client
  observations. High concurrency, cold storage reads, resource accounting,
  larger data sets and performance under live writes require separate runs.

## Local observations

Apple M4 Pro, 64 GiB, macOS 27.0.1 arm64, Rust 1.98.1 release build and
OpenJDK 21.0.13. RustSearch ran first. Hardware was shared with other work.

| Engine | Phase | Build s | Bulk s | Docs/s | Stopped data MiB |
| --- | --- | ---: | ---: | ---: | ---: |
| rustsearch | import | 27.59 | 26.80 | 36242 | 55.2 |
| rustsearch | rebuild | 24.19 | 23.57 | 41345 | 55.1 |
| opensearch | import | 16.19 | 15.22 | 61750 | 43.3 |
| opensearch | rebuild | 16.52 | 15.53 | 60537 | 43.4 |

| Engine | Pass | p50 ms | p95 ms | p99 ms | Errors | Queries/s |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| rustsearch | first_pass | 1.83 | 2.24 | 2.90 | 0 | 536.3 |
| rustsearch | warm_1 | 1.71 | 1.95 | 2.05 | 0 | 580.2 |
| rustsearch | warm_2 | 1.79 | 2.08 | 2.19 | 0 | 559.6 |
| rustsearch | warm_3 | 1.79 | 2.11 | 3.17 | 0 | 553.2 |
| opensearch | first_pass | 3.84 | 5.28 | 13.33 | 0 | 244.9 |
| opensearch | warm_1 | 2.95 | 3.63 | 3.91 | 0 | 335.8 |
| opensearch | warm_2 | 2.71 | 3.41 | 3.66 | 0 | 364.1 |
| opensearch | warm_3 | 2.58 | 3.26 | 3.50 | 0 | 379.5 |

Each build consumed 121,377,890 bytes of NDJSON with SHA-256
`0c38467d9c5d354abb7a06937e4886940ed15d4eb5845112d61664b66a61ac78`.
The first five HTTP requests after restart took 0.95, 2.42, 2.09, 3.50
and 2.14 ms on RustSearch and 44.69, 13.33, 20.87, 16.41 and 29.07 ms
on OpenSearch. The searchable inventory contained 11 RustSearch segments
(57,806,159 logical bytes) and 9 OpenSearch segments (45,383,001 logical
bytes).

RustSearch answered this serial workload faster on this host. OpenSearch
built the index faster and used less storage. Build times include different
commit and refresh implementations. The repeated query set benefits from
caching and OpenSearch was still getting faster between warm passes.
These results do not predict performance on a different deployment.

## Repeat on the same host

A second run from a fresh release build of revision `0fabe8d` returned exit
code 0. All four input digests matched the one above. All 4,000 requests
passed. Warm p95 was 1.73 to 1.78 ms for RustSearch and 3.01 to 3.40 ms for
OpenSearch. Import and rebuild took 49.89 and 39.65 seconds for RustSearch,
19.84 and 16.55 seconds for OpenSearch. Concurrent local builds make
absolute timings noisy. The original run above has complete result rows
but its wrapper lost the exit status after measurement. The repeat
captured both the rows and the exit status.

## Optional concurrency sweep

Use the same prerequisites and release build. Choose the catalogue size
explicitly. Run each command separately on an idle development host.

```sh
nice -n 10 node benchmarks/million.mjs --concurrency --smoke > sweep-smoke.jsonl
nice -n 10 node benchmarks/million.mjs --concurrency 100000 > sweep-100k.jsonl
nice -n 10 node benchmarks/million.mjs --concurrency 1000000 > sweep-1m.jsonl
```

This mode imports once per engine and restarts it. It skips the serial
rebuild and cold pass. A warm-up of 150 sequential requests precedes three
rounds of 1,500 requests at each of 1, 10, 25, 50, 100 and 150 workers.
Round two reverses the order. The smoke check uses 10,000 products, 25
warm-up requests and one round of 150 requests per level. It verifies
wiring and provides no sustained-load evidence.

Every level uses the same fixed sequence and checks as the serial probe.
The five query types receive equal request counts. Each worker starts
its next request after checking the previous response. The concurrency
setting limits outstanding client calls, not server threads or requests
per second. Results include loopback, client scheduling and JSON costs.
Repeated queries may benefit from caches.

Read `phase: "concurrency"` separately from `phase: "warmup"`. Each row
reports successful latency percentiles, successful calls per second,
all requests per second, `http_429`, rejection counts by type and the
rejection percentage in `error_pct`. A 429 is never retried. Its slot
in the request-ordered `latencies_ms` array is null. See `rejected`
for zero-based request indices, types and time to rejection. If all
calls are rejected the three latency percentiles are null. Always
compare throughput and rejection rates alongside latency.

Any other search failure, malformed successful response or incorrect
result aborts the sweep and cancels outstanding requests. Import and
inventory errors, including 429, remain fatal. A successful exit can
include reported search rejections. Compare complete runs only.

See the [measured concurrency results](sweep-results.md) for both data sizes.

## Optional ten-million run

See the [ten-million measurements](ten-million.md) for timings and resource limits on one shared host.

Prepare a disposable host as above. The offline check can also run without
either server, the JDK or environment variables. Run the first two checks
before scheduling the much longer final command.

```sh
node benchmarks/million.mjs --ten-million --check
nice -n 10 node benchmarks/million.mjs --ten-million --smoke > high-ids.jsonl
nice -n 10 node benchmarks/million.mjs --ten-million > ten-million.jsonl
```

Only the bare `--ten-million` form runs the full scale. Each engine imports
once, restarts for the serial passes and concurrency sweep, then rebuilds
once from scratch after the first directory has been removed. The sweep
therefore follows the serial checks. The separate `--concurrency` modes
start without those serial checks. The smoke form loads only IDs 9,990,000
through 9,999,999 and uses the short serial and concurrency workloads.

### Input contract

- IDs 0 through 9,999,999 form 100,000 complete series of 100 variants.
  The first 12 EAN digits are the decimal ID plus 100 padded with zeros.
  This prefix is injective throughout the range. Appending a check digit
  preserves uniqueness. The endpoints are `0000000001007` and
  `0000100000993`. These synthetic numbers imply no product registration.
- The generator checks both endpoints of all 2,000 batches for prefix,
  check digit and duplicates. It validates 1,650 query IDs, expected
  per-series selectivity and coverage of all ten ID bands in the first
  500 queries. The ten-million variant uses stride 79,193, coprime to
  the catalogue size. The smaller benchmarks retain stride 7,919.
- Each bulk payload contains 5,000 actions and at most 618,000 bytes,
  below the 10,000-action and 8 MiB server limits. A full build streams
  exactly 1,233,777,890 bytes. Only one batch is prepared at a time.
  Every action must create the intended ID. Counts, exact byte totals
  and equal input digests across builds are mandatory.

### Resource boundaries

The same filesystem checks apply at this scale. Before each batch, free
space must exceed 10% of the volume plus 25 GiB. Never disable native
OpenSearch watermarks to complete the test. The additional 10M checks
sample memory before setup, every ten batches and before search passes.
The script stops if client RSS reaches 1 GiB, server RSS reaches 4 GiB,
a required reading fails, or the host margin falls below 15%. The host
margin is the percentage from `/usr/bin/memory_pressure -Q` on macOS and
MemAvailable divided by MemTotal in `/proc/meminfo` on Linux. Both need
`/bin/ps`. These indicators are platform-specific. They do not measure
a container's memory quota or impose hard resource limits.

The `memory_samples` rows report the lowest sampled host percentage and
largest sampled server and Node client RSS in bytes for each engine.
Samples may miss transient peaks and do not account for child processes.
A sampled limit violation aborts the run and triggers normal cleanup.
No retries, cache clearing, system tuning or changes to existing services
are attempted. Reserve a quiet window for this opt-in comparison.

## Optional fifty-million run

Prepare the disposable host as above. Run these first, keeping the smoke
output separate from full results.

```sh
node benchmarks/million.mjs --fifty-million --check
nice -n 10 node benchmarks/million.mjs --fifty-million --smoke > high-ids-50m.jsonl
```

The offline check samples both ends of all 10,000 batches, verifies the
payload size transition at ID 10,000,000 and checks 1,650 query IDs.
Smoke uses IDs 49,990,000 through 49,999,999. Neither proves full-scale
performance. Only schedule this command in an isolated maintenance window:

```sh
nice -n 10 node benchmarks/million.mjs --fifty-million --run > fifty-million.jsonl
```

Each of the four builds streams 6,257,777,890 bytes in 5,000-product batches
of at most 628,000 bytes. The process restart, checks and sweep follow the
10M protocol. The new stride spans all ten deciles in the serial pass.
Each series still matches only 100 products. These queries exercise a
larger index with selective matches. Broad queries and vector search
require separate tests. The full run checks for more than 10% plus 35 GiB
free at setup and requests shutdown after four hours. Allow extra time
for cleanup. All existing 10M checks remain, including the sampled
4 GiB data-directory limit. Temporary merges or RSS can abort the run.
Retain partial logs separately. There is no resume checkpoint.

For planning only, scaling the [10M results](ten-million.md) linearly
would require about 136 minutes for imports and rebuilds alone and up to
2.73 GiB per stopped directory. Actual growth and peak usage are unknown.
A completed run still needs comparable CPU limits and controlled caches
for an equal-resource comparison.

### Interrupted 50M attempt (December 16, 2026)

At revision `4ad7343` on an ARM64 Mac, the full command above started
with 225.42 GiB available. The last logged RustSearch import milestone
was 28,200,000 documents. The next disk check that failed returned
`less than 25 GiB headroom before 90% usage`. The process exited 1
and cleaned up the temporary data. No import completed, no queries ran
and the OpenSearch phase never started. This is not a performance result.

To check the limits, use `df -k` on the temporary volume. Divide available
KiB by 1,048,576 to get GiB. Keep more than 10% of total capacity plus
35 GiB at startup and plus 25 GiB during the run (220.82 and 210.82 GiB
here). Other APFS volumes share this space. After cleanup 209.03 GiB
remained. For a retry on this host allow about 242 GiB free before launch:
the running floor plus 16.4 GiB observed loss outside the temporary tree,
4.2 GiB for data and distribution, and 10 GiB reserve. This estimate does
not change the checks or guarantee completion. Keep the memory, directory
size and time limits above. A retry starts at zero.

The runner SHA-256 was
`38ad766ae98cb540d9b13fa42a7b820894ce15999974938d2431d89efb2c3b57`.

## Optional Linux calibration on tmpfs

The existing commands retain the 4 GiB server RSS and data checks.
Use the separate [systemd launcher](../benchmarks/isolated-linux.sh) only
on an approved Linux x86-64 build host with systemd, cgroup v2, procps,
tar, xz, gzip and sha256sum. The launcher requires a trusted administrator.
Only the launcher runs as root. The transient service has a dynamic UID,
a private network with loopback only, private devices, a read-only system
tree, hidden home directories and a new tmpfs. This is local process
isolation. Use trusted inputs and a host approved for this workload.

Prepare an empty staging directory on the build machine. Supply a checked
Node 22.16+ Linux x64 tar.xz and a checked Temurin 21 Linux x64 JRE tar.gz
as NODE_ARCHIVE and JRE_ARCHIVE. Both must have one enclosing directory.
Use a trusted OpenSearch 3.9.0 distribution at OPENSEARCH_DIST. Record
all input digests independently. The bundled manifest detects accidental
changes in transit and cannot authenticate the bundle.

```bash
set -euo pipefail
stage=$(mktemp -d)
cargo zigbuild --offline --locked --release -p rustsearch-server --target x86_64-unknown-linux-musl
mkdir -p "$stage/benchmarks" "$stage/target/release"
cp benchmarks/{million,isolated-profile}.mjs "$stage/benchmarks/"
cp target/x86_64-unknown-linux-musl/release/rustsearch "$stage/target/release/"
cp "$NODE_ARCHIVE" "$stage/node.tar.xz"
cp "$JRE_ARCHIVE" "$stage/jre.tar.gz"
export COPYFILE_DISABLE=1
tar -czf "$stage/os.tar.gz" -C "$OPENSEARCH_DIST" bin lib agent modules
(cd "$stage"
  shasum -a 256 *.tar.* target/release/rustsearch benchmarks/*.mjs > SHA256SUMS
  tar -cf "$stage/bundle.tar" SHA256SUMS *.tar.* target/release/rustsearch benchmarks/*.mjs)
```

Transfer the bundle and reviewed launcher to the trusted host. Verify both
against your recorded hashes before running. Start with the small high-ID
calibration, passing the bundle on stdin and retaining stdout and stderr.

```bash
sudo bash benchmarks/isolated-linux.sh smoke < bundle.tar > smoke.log 2>&1
```

Select one size at a time. Review logs and available capacity before any
increase. There is no automatic escalation. The accepted arguments are
`smoke` (10,000 high IDs), `100k`, `1m`, `10m`, `25m` and `50m`. The latter five
start at ID zero. Each uses the 50M generator, one import and one rebuild
per engine, serial queries and a concurrency sweep. Smoke and 100k use shorter
query runs. A 15-minute unit deadline covers smoke, 100k and 1m. Larger profiles
have four hours. Time includes bundle input and unpacking.

The aggregate CPU quota is two CPUs shared by all processes, with 256
tasks maximum. The 48 GiB tmpfs is a filesystem ceiling, not reserved
RAM. Storage, unpacked tools and both client and current server memory
all charge the same cgroup. The high threshold is 16 GiB, maximum 20 GiB
and swap allowance zero. The client checks for at least 32 GiB host
memory available before the run. During import it checks the group below
15 GiB and more than 15% free tmpfs inodes before each batch. The regular
filesystem and host memory guards remain. Only the isolated profiles
sample server RSS and data at 8 GiB each. Client RSS remains below 1 GiB.
Independent sampled ceilings cannot be added to determine usable space.
The combined limit can stop the run first. Never weaken the standard
checks to finish a measurement.

Record the `isolation` and `memory_samples` rows, all input hashes, errors
and exit status. Peaks are samples and can miss transient merges. A
failure leaves a partial log. The temporary filesystem disappears on
unit teardown. Results measure tmpfs with shared CPU limits. They do
not establish physical disk performance, cold-cache behavior, durability
or capacity for a larger profile.

### Isolated calibration, 16 December 2026

Linux x86-64 KVM, systemd 257, 12 logical CPUs on the host, about
62 GiB RAM. Both engines ran sequentially under the same two-CPU service
quota on tmpfs with Node 22.16.0 and Temurin JRE 21.0.13.1. OpenSearch
3.9.0 used the reduced module layout above. The release executable was
built locally from 4138436 with Rust 1.98.1 for x86_64-unknown-linux-musl,
SHA-256 `471a33c9f79a9b7228e8d43bfabd068ad56f25cf31051442ababa76c10eac927`.
The high-ID smoke preceded addition of the 100k selector.

Each size passed 1,025 requests per engine, including warmup, with no
errors or 429s. All four bulk streams per size had the same digest.
At 100k each contained 11,937,890 bytes with SHA-256
`52b555290621bdef2bbcaa08792e8dc22db9093551eea2e6489bbc5b89b99fdd`.

| Documents | Engine | Import s | Rebuild s | Sampled server RSS bytes | Sampled data bytes | Sampled service bytes |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 10,000 | RustSearch | 1.065 | 1.054 | 37,306,368 | 569,899 | 1,181,929,472 |
| 10,000 | OpenSearch | 10.055 | 8.099 | 1,374,343,168 | 490,383 | 2,480,762,880 |
| 100,000 | RustSearch | 8.007 | 7.275 | 119,042,048 | 5,716,341 | 1,308,504,064 |
| 100,000 | OpenSearch | 23.914 | 21.938 | 1,382,821,888 | 9,471,049 | 2,528,661,504 |

These are single calibration runs. Build times exclude startup. The
100k builds total 61.134 seconds. A simple 500-fold extrapolation gives
about 8.5 hours for the builds alone, beyond the four-hour unit deadline.
Startup costs, JVM warmup, merges and dataset size make linear scaling
unreliable. Use the larger calibration below to reassess the budget.

### Isolated million-product calibration, 16 December 2026

Run `sudo bash benchmarks/isolated-linux.sh 1m < bundle.tar > 1m.log 2>&1`
with the 644d017 launcher and the same executable and bundle as at 100k.
This profile uses the two-CPU service, tmpfs and 900-second deadline
described above. The completed input streams contain 121,377,890 bytes
each with SHA-256
`0c38467d9c5d354abb7a06937e4886940ed15d4eb5845112d61664b66a61ac78`.

RustSearch imported the million documents in 96.604 s and rebuilt them
in 100.819 s. Sampled peaks were 403,972,096 bytes of server RSS,
282,427,392 bytes of client RSS, 59,227,942 bytes of data and
1,712,332,800 bytes for the service.

RustSearch completed 26,556 requests successfully and rejected 2,594
with HTTP 429. The 2,000 serial requests and 150 warmup requests all
succeeded. The table counts rejections separately for each set of
1,500 attempts, without retries. The second round ran in reverse order.

| Workers | Round 1 | Round 2 | Round 3 | Rejected out of 4,500 |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 0 | 0 | 0 | 0 |
| 10 | 0 | 0 | 0 | 0 |
| 25 | 0 | 0 | 0 | 0 |
| 50 | 10 | 0 | 31 | 41 (0.91%) |
| 100 | 217 | 220 | 464 | 901 (20.02%) |
| 150 | 414 | 558 | 680 | 1,652 (36.71%) |

OpenSearch imported the same documents in 126.353 s. The stopped import
directory measured 45,534,284 bytes. This is a point measurement.
The 900-second service deadline interrupted round 3 at concurrency 1,
request index 814. The runner exited 1 and systemd recorded a timeout.
Only completed rows count. All 20,150 recorded OpenSearch requests
succeeded, including both complete rounds at every level, with zero
HTTP 429s. Across those same rows RustSearch returned 1,419 HTTP 429s.
The interrupted round, OpenSearch rebuild and its final per-engine
resource samples are unavailable. The service memory peak observed
before timeout was 2,749,808,640 bytes with no recorded OOM events
at that sample. This partial run cannot establish overall throughput
parity or the cause of the rejections.

Keep 50M on hold. Four builds of 50 million documents in four hours
require at least 13,889 documents/s across the sequential builds before
allowing time for queries, restarts or setup. Observed rates were 10,352
and 9,919 documents/s for RustSearch and 7,914 documents/s for the
OpenSearch import. At unchanged rates these three phases alone would
take about 4.50 hours (323.776 s times 50). This is a budget check,
not a forecast. Test the cost of refreshing after each bulk separately
before considering another large run. Keep the existing resource limits.

### Compare bulk refresh policies in isolation

To separate indexing time from the query sweep, use the same verified
bundle layout with the updated runner. Run the small profile first.

```bash
sudo bash benchmarks/isolated-linux.sh smoke --refresh-ab < bundle.tar > refresh-smoke.log 2>&1
sudo bash benchmarks/isolated-linux.sh 1m --refresh-ab < bundle.tar > refresh-1m.log 2>&1
```

Only these two sizes accept the extra flag. Both keep the 900-second
deadline and all isolation checks. Without the flag the original sweep
still runs. Each engine starts with two independent empty data paths:

- `each` sends `refresh=true` on every 5,000-document bulk.
- `final` sends `refresh=false` and issues one explicit index refresh
  after the last batch. Automatic background refresh remains possible.
  RustSearch still commits each batch.

Both paths check every bulk status and ID, identical input SHA-256,
the visible document count and a final flush. Compare `build_ms` including
the refresh policy, count and flush. Startup and verification after restart
are separate. Each restart must pass a full count, exact source checks
and EAN searches on sampled IDs spanning batch boundaries and endpoints.
The digest covers the input stream. Only sampled stored documents are
compared. Per-engine memory samples cover both phases. The order is fixed,
so system caches and competing work may affect differences. This test
does not measure search saturation, crash recovery or disk throughput.

### Refresh comparison, 16 December 2026

The 10k smoke and 1M runs both exited 0 with runner dc2eb61 on the
same isolated Linux setup and release binary as above. All four 1M
streams matched the earlier 121,377,890-byte input digest. After each
restart the count was 1,000,000. Source and EAN checks passed for IDs
0, 4999, 5000, 500000 and 999999.

| Run order | Engine | Policy | Startup s | Bulk s | Build s | Documents/s |
| ---: | --- | --- | ---: | ---: | ---: | ---: |
| 1 | RustSearch | each | 0.246 | 93.649 | 98.626 | 10,139 |
| 2 | RustSearch | final | 0.164 | 95.061 | 100.055 | 9,994 |
| 3 | OpenSearch | each | 42.840 | 97.026 | 104.634 | 9,557 |
| 4 | OpenSearch | final | 42.354 | 85.544 | 100.910 | 9,910 |

The sampled service peaks were 1,654,194,176 and 2,724,986,880 bytes
respectively. Server RSS peaks were 431,706,112 and 1,413,640,192 bytes.
Data peaked at 60,053,775 and 217,151,914 bytes. These samples cover both
policies per engine. Fresh processes used separate data directories, but
the second policy could benefit from warmer filesystem caches. A single
fixed-order trial cannot isolate a causal speedup.

At these rates an import and rebuild on each engine at 50M would take
about 5.65 hours with per-batch refresh or 5.58 hours with final refresh
before setup and queries. This assumes a rebuild costs the same as the
import and linear scaling. Neither estimate supports scheduling 50M
under the four-hour cap. Keep the existing default and guards.

### Optional four-CPU import calibration

Rebuild the bundle with the matching runner and profile. On an authorized
isolated host, check available capacity and run the smoke test first.

```sh
sudo bash benchmarks/isolated-linux.sh smoke --refresh-ab --four-cpu < bundle.tar
sudo bash benchmarks/isolated-linux.sh 1m --refresh-ab --four-cpu < bundle.tar
```

These are the only two accepted sizes for this option. Both engines share
the same sequential service with a verified quota of four CPU equivalents.
The JVM sees four processors and Rayon uses four threads. The default profile
still limits the service to two CPU equivalents and uses two JVM processors
and one Rayon thread. The profiles therefore vary runtime parallelism as
well as the quota. Host contention and warm caches can affect the fixed
order (RustSearch first, per-batch refresh before final refresh on each).
The 900-second limit, private tmpfs, network isolation, memory guards and
8 GiB per data directory and server RSS limits still apply. The test only
compares imports and restart checks on tmpfs. It cannot establish disk-cold
latency, storage durability or capacity at 50 million documents.

On 2026-12-16 the Linux x86-64 smoke run completed all four imports of
10,000 rows with the same input digest, count and four sampled IDs after
each restart. The largest observed service memory sample was 2,480,427,008
bytes. The retained local smoke log including the launcher's exit marker
has SHA-256 `2555545945371401a48fff44f6c938526e113ab54c37659a28090891eb1067e5`.

### Four-CPU 1M result, 16 December 2026

Runner 59c964c on the same Linux x86-64 build host used the same
RustSearch executable as the two-CPU import comparison (SHA-256
`471a33c9f79a9b7228e8d43bfabd068ad56f25cf31051442ababa76c10eac927`).
The preflight saw 12 logical CPUs and about 60 GiB available memory.
The service exited 0. Each import processed 121,377,890 input bytes
with SHA-256 `0c38467d9c5d354abb7a06937e4886940ed15d4eb5845112d61664b66a61ac78`.
All four restarts confirmed 1,000,000 documents and the same five
source and EAN samples as the two-CPU trial.

| Order | Engine | Policy | Startup s | Bulk s | Build s | Documents/s |
| ---: | --- | --- | ---: | ---: | ---: | ---: |
| 1 | RustSearch | each | 0.273 | 109.813 | 115.731 | 8,641 |
| 2 | RustSearch | final | 0.168 | 95.964 | 100.850 | 9,916 |
| 3 | OpenSearch 3.9.0 | each | 44.553 | 93.926 | 101.978 | 9,806 |
| 4 | OpenSearch 3.9.0 | final | 36.829 | 60.198 | 72.211 | 13,848 |

| Engine | Peak sampled service bytes | Server RSS bytes | Peak sampled data bytes |
| --- | ---: | ---: | ---: |
| RustSearch | 1,639,149,568 | 406,138,880 | 59,876,462 |
| OpenSearch | 2,793,164,800 | 1,469,423,616 | 203,732,500 |

These peaks span both policies. The local log including the exit marker
has SHA-256 `f088ab06f379e67c5a9573e2ab4c2c51eb31eae7e5c34e51862fa4a4bdc798b8`.
Treat this as a single fixed-order observation. The final policy ran
second for both engines and could benefit from warmer caches. Neither
RustSearch build improved over the two-CPU observation.

For planning, multiply each pair of build times by 50 for scale and
two for the rebuild. This gives 6.05 hours for each-batch refresh and
4.81 hours for final refresh before startup, verification and searches.
Multiplying sampled data peaks by 50 gives about 2.79 GiB for RustSearch
and 9.49 GiB for OpenSearch. Actual merge peaks and RSS may scale
differently. Neither the four-hour profile nor the 8 GiB data guard
has demonstrated sufficient margin. No 50M run was started. A larger
trial would first need an isolated intermediate capacity measurement
and a separately agreed run window.

### What still blocks a comparable 50M run

| Resource or comparison | Evidence from the four-CPU run | Next decision |
| --- | --- | --- |
| Elapsed time | The linear estimates exceed the four-hour profile by roughly 48 to 123 minutes before queries. | Measure a larger intermediate import and rebuild before reserving a longer window. The time limit is a profile choice. |
| Temporary data | OpenSearch's 9.49 GiB linear estimate exceeds the per-directory stop by 1.49 GiB. | Measure live merge peaks as well as final size. A larger volume alone leaves the directory stop unchanged. |
| Combined memory | The 1M service sample peaked at 2.60 GiB. The watchdog stops at 15 GiB, below the 16 GiB high threshold and 20 GiB hard cap. | Monitor the whole cgroup, including tmpfs pages, runtime, client and server. Sampled peaks can miss short spikes. Keep swap disabled. |
| Individual processes | Server RSS must stay below 8 GiB and the client below 1 GiB. | Verify each independently. RSS can include shared pages. Adding process peaks to a cgroup reading would double count memory. |
| Filesystem | The private 48 GiB tmpfs must retain more than 29.8 GiB free (25 GiB plus 10 percent) and more than 15 percent of its inodes. | Account for unpacked tools and simultaneous directories. tmpfs capacity is distinct from the memory limit. |
| Comparable hardware | Both processes received the same service quota sequentially on a shared VM. | Record contention and CPU throttling, reverse the trial order and repeat under equivalent, reserved resources. |
| Cold and warm reads | A process restart leaves the host page cache intact. The timed imports used memory-backed files. | Require a private, bounded disk-backed filesystem and a reproducible cold-start method. Record warm repetitions separately. Never clear a shared host's caches. |

A disk-backed trial needs its own verified mount and resource checks.
The current runner deliberately requires tmpfs. Do not bypass that check
or infer physical storage performance from these measurements.
