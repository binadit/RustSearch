# Independent installation and migration pilot

RustSearch is designed as an alternative to OpenSearch for local full-text search.

An external operator should be able to follow these steps without developer
intervention. Record the first point where help is needed, even if a later
attempt succeeds. This is a trial protocol. No independent result is claimed.

## Prepare a disposable environment

Use a private Unix development machine, a non-root account, Git, rustup,
a native compiler and Node.js 24. Use only synthetic data. Reserve a
dedicated, disposable OpenSearch 3.9.0 reference node on HTTP loopback
port 19263, isolated from other users. The migration test creates, changes
and deletes a random index. Never point it at a shared node or disable
security on an existing installation. If the isolated node is unavailable,
record migration as blocked. You can still run recovery.

## Build and start

In a fresh checkout, follow [the source build](installation.md#build-from-source)
on main, without switching to the published beta. Record the commit and
the actual version. Use the same revision for every step. Complete the
[three-request example](../README.md#index-and-search-json-in-three-requests),
stop the server and repeat the search after restarting on the same demo
directory. Record whether the same ID and source returned. Stop the demo.

## Migrate and restore

Run each command from the checkout root and record its exit code. Stop on
any unexpected failure. The transfer harness launches a separate debug
build using the same source revision. Recovery uses the local release build.

```sh
git rev-parse HEAD
node --version
export CARGO_TARGET_DIR="$PWD/target"
cargo +1.98.1 build --locked -p rustsearch-server
node benchmarks/export.mjs 19263 --transfer
node benchmarks/restore-drill.mjs ./target/release/rustsearch
```

- [Migration](verify-export.md) should report verified import, drift
  detection, unchanged target and two snapshots differing by one deletion,
  one addition and one changed integer. An unexpected write or missed
  drift is a failure even if counts agree.
- [Recovery](restore-drill.md) uses a separate 1,000-document fixture.
  Check for one absent change of each kind and zero unreconciled changes
  after restart. Record the four recovery timings. The script replays
  known inputs. It cannot reconstruct missing production changes.
- A zero exit code on both tests does not establish a safe production
  cutover. The migrated index and restored fixture are different datasets.

Stop the disposable reference node. Keep the original installation intact
and dispose only of the temporary pilot resources you created.

## Report template

Copy this table into a private report. Include sanitized failure descriptions
and the first failing step. Omit credentials, paths, request bodies, machine
names and private data. Obtain permission before publishing any results.

| Observation | Result |
| --- | --- |
| Date, external operator role, prior experience | |
| Commit, binary version, OS, CPU architecture, Rust, Node, OpenSearch | |
| Dependency cache warm or empty, build time, first start | |
| Ticket ID and source preserved after restart | |
| Migration exit code, verified differences and readback | |
| Restore exit code, four timings, missing and unreconciled changes | |
| Assistance required, documentation gaps and unexpected behavior | |
| Accepted, rejected or blocked, with reason | |
