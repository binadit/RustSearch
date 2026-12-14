# Dependencies and process isolation

RustSearch is designed as an alternative to OpenSearch for local full-text search.

## RS-02 - Embedding RustSearch components

The [counter](../facets/Cargo.toml) counts a stable document ID once per field and value. A host can link the crate without running the HTTP service. Pin the version or revision in the host manifest and lockfile, then run both test suites when that pin changes. A shared indexing library does not make different applications' data directories interchangeable.

| Component | Main dependencies | Boundary |
| --- | --- | --- |
| [rustsearch-facets](../facets/Cargo.toml) | Rust standard library | The caller supplies the authorized document set and stable IDs. A page of results produces page counts only. |
| [rustsearch-core](../core/Cargo.toml) | Tantivy, rustsearch-facets, Serde, serde_json, time, thiserror, getrandom | Counts over the filtered set before pagination. The document or group ID determines the unit. |
| [rustsearch-server](../server/Cargo.toml) | rustsearch-core, Axum, Tokio, Serde, serde_json, tempfile, subtle, flate2, crc32fast, getrandom | Loopback HTTP process with a dedicated data directory. |
| Host application | Its own search, storage and authorization code | The host owns source adapters, permissions, validity filters, citations and domain ranking. |

Inspect production dependencies from this workspace.

```sh
cargo tree --locked -p rustsearch-server -e normal
cargo tree --locked -p rustsearch-facets -e normal
```

Check the host's dependency graph separately. A counter-only integration should pull in just the counter from this project. For shared indexing logic, compare token positions, scores, ordering and stable source references before switching. Embeddings, HNSW and hybrid ranking need separate experiments with a fixed model and known source filters.

[Vector retrieval](../core/src/vectors.rs) is a bounded exact scan over
caller-supplied float vectors. It uses Tantivy for storage and filtering.
The application owns the embedding model, dimensions, source selection and
domain policy. The standalone counter neither embeds text nor requires
Tantivy, a model runtime, a database driver or a network server.

### Synthetic embedded host

The [passage probe](../benchmarks/embedded/src/main.rs) has an independent
Cargo workspace, lockfile and exact path dependency on rustsearch-facets
0.2.0-beta.1. The isolation script checks the direct normal dependencies of
all three root crates. It then verifies that the resolved host graph contains
only two local packages, the probe and the counter. The
[SHA-256 file](../benchmarks/embedded/facets.sha256) pins the manifest and
source bytes because a path dependency can change without a version bump.
Review changes to the boundary before updating the graph or hashes.

The fixture contains ten invented passages. The host chooses one tenant,
public access, an effective year in a half-open interval and the word
`harbor` before counting. Five passages remain, from three documents.
The probe compares exact passage IDs, sections and wording. It checks
independent expected totals for courts, areas and years, including a
repeated area and a document crossing pages. Its `page` counts cover only
the returned passages. Its `whole` counts cover all five authorized matches,
including for zero-size and out-of-range pages. Adding page counts would
double-count the first document.

This is a synthetic integration with no account, HTTP or MCP interface.
It supplies evidence for the counter boundary only. It cannot certify
authorization, ranking, citations or whole-result counts in another host.

### Scoped REST checks with the same passages

Run the [REST probe](../benchmarks/passages.mjs) from the project root on
Unix with Node.js 22 or later. Disable Node's environment proxy for this
local test. It starts its own loopback server and generates temporary
credentials in a private directory. It accepts no server address.

```sh
cargo build --locked -p rustsearch-server
node benchmarks/passages.mjs
```

The ten invented passages go into three physical indexes. A reader with
`read:demo-public` can see all eight passages in that index, including
expired and future versions. The host chooses the effective year. A date
filter is a query condition, never a permission boundary. The reader cannot
search or fetch the two other indexes, use global multi-get or delete a
passage. An administrator verifies that the protected passages exist.

Before and after reopening the same catalog, the probe runs 40 searches
per session. It checks four effective years (2024, 2025, 2026 and 2030),
five page windows including an empty page and zero size, and two ways of
counting rulings. The validity interval includes the start year and
excludes the end year. Stable passage IDs and source fields must match the
requested page exactly. For each court, area and year, independent sets of
IDs check passage counts with a cardinality child and ruling counts with
`distinct_by`. All buckets cover the whole filtered result, even on a page
with no hits. The embedded host separately checks page-local counts.

These checks exercise RustSearch HTTP and index grants only. Another host's
REST and MCP interfaces, domain permissions and document retrieval still
require downstream tests.

## RS-03 - Run the isolation test

Run from the repository root with Bash, Cargo, rustc, curl, jq, ps, mkfifo and either sha256sum or shasum.

```sh
cargo build --locked -p rustsearch-server
bash benchmarks/isolation.sh
```

[The test](../benchmarks/isolation.sh) creates two temporary local catalogs with the same index name and document ID but different EANs. The operating system chooses free loopback ports. The script accepts no existing server addresses or data directories. It needs no external database. Cleanup stops the test processes and removes their temporary files.

1. Within five seconds each catalog must return only its own document.
2. The script sends SIGKILL to the trial process, checks the exit code and queries the control server. It then reopens the trial directory and checks both catalogs again.
3. A third process tries to write an 80-field schema that succeeded under normal limits. With a tiny file size limit, the script expects an HTTP server error or a dropped connection with verified SIGXFSZ. The control query must still pass.
4. A separate Cargo workspace receives a deliberate compiler error. The script requires the specific diagnostic from an offline, locked workspace build and queries the control catalog again.

A single independent host process stays alive across these steps. It uses
a compiled-in fixture and private named pipes. The script checks its answers
before the faults, after termination, after restart, after the failed write
and after the failed build. Each reply must arrive within five seconds.
Reported microseconds cover the local assertions and searches only. Five
samples cannot establish performance under load. The host, failed build
and HTTP server use separate build destinations.

Each server process gets 30 CPU seconds, two Tokio workers, two Rayon workers and a file size limit of 65,536 Bash blocks. The failed-write case uses one block. Linux also caps virtual address space at 2 GiB. Normal HTTP checks stop if the sampled resident set reaches 512 MiB. On macOS this sampling is the memory check. It can miss peaks between requests.

### Earlier macOS results

The control queries passed. The constrained write ended with SIGXFSZ and the script passed ShellCheck. After SIGKILL, a new process reopened the trial directory and found the acknowledged EAN `00002`. The control server still returned only `00001`. The interruption happened after acknowledgement.

### Optional PostgreSQL host test

Run as a non-root user with matching local PostgreSQL tools
(`initdb`, `pg_ctl`, `psql` and the server binaries) on PATH. The ordinary
isolation check still works without PostgreSQL.

```sh
cargo build --offline --locked -p rustsearch-server
bash benchmarks/isolation.sh --postgres
```

The [fixture helper](../benchmarks/embedded/postgres.sh) initializes its
own cluster inside a private directory under `/tmp`. The server has no TCP
listener. Clients use an explicit Unix socket with private permissions,
local trust and a clean environment. Run under a dedicated account when
other processes share the machine. Processes with the same OS identity
can also reach the socket. Cleanup stops the cluster before removing its
directory. A failed stop preserves the directory for inspection.

At baseline, after killing and restarting the trial, after the file limit
failure, after the rejected build and after a clean PostgreSQL restart,
the test records a committed checkpoint. It checks SQL connectivity,
the absence of a TCP listener and the following two roles in separate
read-only snapshots.

- Row-level security lets the reader see eight public passages from one
  tenant. The same embedded process reads fresh rows via the private pipe
  and checks the five matching passages, exact text, page counts and
  whole-result counts. PostgreSQL independently computes the hit count
  and six buckets using `COUNT(DISTINCT ruling)`. Both must match the
  fixed expected results.
- A second role has SELECT permission without an applicable row policy.
  SQL and the embedded host must return zero hits and no buckets, even
  immediately after the authorized request.

The fixture uses simple delimiters and synthetic plain text only. Database
connections belong to the test harness. The Rust host continues to depend
only on the counter. Its printed timings exclude SQL, process startup
and pipe transport. SQL statements have a five-second timeout. The final
check reads all six checkpoints in order and all ten source rows by count.

On December 14, 2026 on macOS arm64 with PostgreSQL 16.15, both the default
and database-backed probes passed. The file-size fault ended with
SIGXFSZ. All twelve role checks and six committed checkpoints passed even
with unusable inherited PostgreSQL connection settings. An embedded unit
test changes one eligible passage and requires the host to reject the
result, guarding against fallback to the compiled fixture.

### Remaining work

- Repeat with an interruption during a transaction. The Linux volume check below exercises a failed new index write.
- Repeat with an independently rebuilt index and a database in a full host application. Compare readiness, hits, source text, latency and error rates before, during and after each fault. The synthetic SQL checks run at discrete points. They do not measure concurrent traffic, downstream REST or MCP authorization, or a full host index rebuild.
- Exercise power loss and process termination during schema expansion. The [HTTP tests](../server/tests/http.rs) cover concurrent additions, failed publication, stray staging directories and reopening. These simulated faults leave power-loss behavior to be measured separately.

### Optional Linux test with an actual full volume

Run [tmpfs.sh](../benchmarks/tmpfs.sh) only on a disposable native Linux
machine with rootful local Podman, private cgroup v2 namespaces, Bash, file,
nsenter and curl. Review the script and [helper](../benchmarks/tmpfs-fill.c)
before using host privileges. Supply a trusted static Linux RustSearch
binary matching the machine as `STAGING/rustsearch`. The
[container preparation step](container.md) produces a suitable directory.

```sh
# Use a prepared local context. No registry or network connection is needed.
sudo bash benchmarks/tmpfs.sh "$context"
```

By default the script builds the helper with the Linux host's `cc -static`.
If the host lacks a static compiler, cross-compile it on a build machine,
then include the verified binary in the staging directory. For example,
for x86-64 Linux:

```sh
zig cc -target x86_64-linux-musl -static -Os -Wall -Wextra -Werror \
  benchmarks/tmpfs-fill.c -o "$context/tmpfs-fill"
```

This optional probe uses a temporary image built from scratch, two
non-root server processes and two separate network namespaces. No host
directory is mounted or port published. The test enters the relevant
network namespace only to issue loopback HTTP calls. It checks the
container label before each request and helper invocation. The helper
checks the run identifier, UID, CPU quota (one CPU), memory limit
(512 MiB), separate tmpfs device (16 MiB) and catalog ownership. Only
the trial helper can create its fixed, exclusive filler file.

A pass requires an actual ENOSPC write failure with zero free blocks,
a failed HTTP write to a new index, no published mapping for that index,
and successful searches for the original documents in both containers.
After releasing the filler, the identical write must succeed and the
document must be readable. The control process must retain its distinct
document throughout. Missing isolation controls fail the test. Cleanup
removes the two disposable containers and temporary image tag.

This tests a local memory-backed volume and a separate RustSearch control,
without an external application or production database. It does not
simulate a physical device failure or an out-of-memory kill. Retain the
Linux architecture, Podman version and command output with the test result.

### Linux run on December 14, 2026

On native x86-64 with Podman 6.1.4, both containers reported one CPU,
512 MiB of memory and a private 16 MiB tmpfs. The static server built
from revision `73a8bdb` had SHA-256
`f53c636bbef8e42c901c38ac6d62eeaa96895b9194abdfe8cc61a3518dab94be`.
The filler reached ENOSPC after 16,740,352 bytes, with zero free blocks.
The write returned HTTP 500 and the mapping stayed absent. Both original
documents remained searchable. The retry succeeded after freeing space.
The script exited with status 0.
