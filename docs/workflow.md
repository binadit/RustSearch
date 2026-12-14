# Single-client catalog replay

RustSearch is designed as an alternative to OpenSearch for local full-text search.

This optional probe uses the official synchronous Python client. It runs a private
RustSearch CLI on an ephemeral loopback port with temporary storage and an
owner-only bearer file. The optional second argument selects a local unauthenticated
OpenSearch test server. A server supplied by port is never restarted.

Run from the repository root with a Python virtual environment outside the checkout.

```sh
cargo build --locked -p rustsearch-server
envdir=$(mktemp -d)
python3 -m venv "$envdir"
"$envdir/bin/python" -m pip install opensearch-py==3.2.0
"$envdir/bin/python" benchmarks/workflow.py target/debug/rustsearch 19263
```

Omit `19263` to run RustSearch alone. Use a disposable reference server.
To compare restarts, supply a trusted disposable OpenSearch 3.9.0 test distribution
with plain local HTTP enabled. Use its normal Java environment. The probe sets
a random cluster name, temporary data and log directories, single-node discovery
and ephemeral loopback ports. It checks the cluster name before writing and only
stops its own child process. Do not supply a production installation.

```sh
"$envdir/bin/python" benchmarks/workflow.py target/debug/rustsearch \
  --reference-binary /path/to/opensearch/bin/opensearch
```

Every run generates fresh names ending in `-blue`, `-green` and `-live`.
Successful runs print one JSON record per server. Redirect stdout to retain
the evidence. Any failed assertion exits nonzero.

1. Write one product to the blue index and verify it through a read alias.
2. Stage green. Update product a from 100 to 110 using its sequence number
   and primary term. Retry with the stale pair and a different price. Verify
   both this update and a duplicate create return 409. Submit three creates
   in one bulk request and check ordered results for a duplicate (409), a
   successful item (201) and an invalid price (400).
3. Confirm the invalid product is absent, correct it and resubmit only that
   item (201). Blue must still serve the original product.
4. Switch the alias in one remove/add request. Verify alias metadata, search
   hits and individual documents. Product a must be version 2 and the other
   two version 1. Restart each privately launched engine against the same
   data directory and repeat those assertions.
5. Roll back to blue in one request. Verify the original price and version.
   Remove the alias, delete only indices created by this run and verify absence.

Only a reference server supplied by port reports `"restart":"skipped"`. The fixture covers a
single writer and sequential reads. It does not establish concurrent visibility,
power-loss durability, automatic retry safety for arbitrary failures, or throughput.
