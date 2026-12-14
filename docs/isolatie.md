# Dependencies and process isolation

## RS-02 - Embedding RustSearch components

The [counter](../facets/Cargo.toml) counts a stable document ID once per field and value. A host can link the crate without running the HTTP service. Pin the version or revision in the host manifest and lockfile, then run both test suites when that pin changes. A shared indexing library does not make different applications' data directories interchangeable.

| Component | Main dependencies | Boundary |
| --- | --- | --- |
| [rustsearch-facets](../facets/Cargo.toml) | Rust standard library | The caller supplies the authorized document set and stable IDs. A page of results produces page counts only. |
| [rustsearch-core](../core/Cargo.toml) | Tantivy, rustsearch-facets, Serde, time, thiserror | Counts over the filtered set before pagination. The document or group ID determines the unit. |
| [rustsearch-server](../server/Cargo.toml) | rustsearch-core, Axum, Tokio, serde_json, tempfile, subtle | Loopback HTTP process with a dedicated data directory. |
| Host application | Its own search, storage and authorization code | The host owns source adapters, permissions, validity filters, citations and domain ranking. |

Inspect production dependencies from this workspace.

```sh
cargo tree --locked -p rustsearch-server -e normal
cargo tree --locked -p rustsearch-facets -e normal
```

Check the host's dependency graph separately. A counter-only integration should pull in just the counter from this project. For shared indexing logic, compare token positions, scores, ordering and stable source references before switching. Embeddings, HNSW and hybrid ranking need separate experiments with a fixed model and known source filters.

## RS-03 - Run the isolation test

Run from the repository root with Bash, Cargo, rustc, curl, jq and ps.

```sh
cargo build --locked -p rustsearch-server
bash benchmarks/isolation.sh
```

[The test](../benchmarks/isolation.sh) creates two temporary local catalogs with the same index name and document ID but different EANs. The operating system chooses free loopback ports. The script accepts no existing server addresses or data directories. It needs no external database. Cleanup stops the test processes and removes their temporary files.

1. Within five seconds each catalog must return only its own document.
2. The script sends SIGKILL to the trial process, checks the exit code and queries the control server. It then reopens the trial directory and checks both catalogs again.
3. A third process tries to write an 80-field schema that succeeded under normal limits. With a tiny file size limit, the script expects an HTTP server error or a dropped connection with verified SIGXFSZ. The control query must still pass.
4. The compiler receives a deliberately broken source file in the temporary directory. The script verifies the expected error and queries the control catalog again.

Each server process gets 30 CPU seconds, two Tokio workers, two Rayon workers and a file size limit of 65,536 Bash blocks. The failed-write case uses one block. Linux also caps virtual address space at 2 GiB. Normal HTTP checks stop if the sampled resident set reaches 512 MiB. On macOS this sampling is the memory check. It can miss peaks between requests.

### Earlier macOS results

The control queries passed. The constrained write ended with SIGXFSZ and the script passed ShellCheck. After SIGKILL, a new process reopened the trial directory and found the acknowledged EAN `00002`. The control server still returned only `00001`. The interruption happened after acknowledgement.

### Remaining work

- Repeat on Linux. Test a real ENOSPC condition only on a small, quota-limited disposable volume. Include hard memory and CPU quotas, a failed Cargo workspace build and interruption during a transaction.
- Repeat with a separate embedded host, fixture database and independently rebuilt index. Compare readiness, hits, source text, latency and error rates before, during and after each fault. The current control is another RustSearch instance.
- Exercise power loss and process termination during schema expansion. The [HTTP tests](../server/tests/http.rs) cover concurrent additions, failed publication, stray staging directories and reopening. These simulated faults leave power-loss behavior to be measured separately.
