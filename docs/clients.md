# OpenSearch client compatibility

Use a disposable local index to check the calls your application needs. The probes use the official clients without custom transports or response adapters. Passing these examples covers the operations below. It does not imply full OpenSearch compatibility.

See the [typed Java probe](java-client.md) for JDK 21. On main, `typed_keys=true` works with the six numeric metrics, keyword terms and cardinality children. Typed terms on numeric fields return HTTP 400.

See the [transport checks](transport.md) for request cancellation, compression and timeouts.

## Python

The [Python probe](../benchmarks/client.py) runs on Unix with the official `opensearch-py` package. The tested versions are Python 3.14.7 and `opensearch-py` 3.2.0. Python and the client are optional test dependencies. RustSearch has no Python runtime dependency.

From the repository root, build the CLI from `main` and install the client into a private test environment.

```sh
cargo build --locked -p rustsearch-server
python3.14 -m venv target/pythonclient
target/pythonclient/bin/python -m pip install 'opensearch-py==3.2.0'
target/pythonclient/bin/python benchmarks/client.py target/debug/rustsearch
```

The first argument must point to a trusted local RustSearch executable. The probe starts it with a temporary data directory, a free loopback port and newly generated tokens. It stops that process and removes the temporary directory on exit. No existing RustSearch instance or credentials are needed.

For a comparison, start a separate disposable OpenSearch instance listening on plain HTTP on loopback with no authentication, then append its port. The probe creates and deletes a unique test index on each supplied port. Never supply a production port.

```sh
target/pythonclient/bin/python benchmarks/client.py target/debug/rustsearch 19263
```

### Verified behavior

The same document and query calls passed on RustSearch `0.2.0-beta.1+main` and OpenSearch 3.9.0. The released RustSearch `0.2.0-beta.1` binary returns HTTP 404 at `indices.refresh()`. Explicit index refresh, multi-search and numeric metrics require the newer build.

| Client call | What the probe verifies |
| --- | --- |
| `info`, `ping`, `indices.create`, `indices.exists`, `indices.delete` | Read the server version, create an explicitly mapped index and confirm cleanup. |
| `exists`, `get` | An absent ID returns false from the existence check and raises `NotFoundError` with HTTP 404 on retrieval. |
| `create`, `get_source` | Creating a duplicate ID raises `ConflictError` with HTTP 409 and `version_conflict_engine_exception`. The original source stays intact. |
| `index`, `bulk`, `mget` | A conflicting create and successful index action return individual statuses 409 and 201. Multi-get preserves order, Unicode and missing IDs. |
| `search`, `update`, `count` | Combine text with an exact filter, sort by a number, update one field and verify the source and count. |
| `indices.refresh`, `msearch` | Run an exact phrase query and a filtered statistics aggregation in one batch. Inspect each status and compare the IDs, count, extrema, sum and average. |
| `delete` | Verify document absence and the remaining count. |

The temporary RustSearch process also checks bearer authorization. A missing token raises `AuthenticationException` with HTTP 401. A reader can count documents on the assigned index. A write with that token raises `AuthorizationException` with HTTP 403. The reference server runs a separate unauthenticated comparison.

The client uses a ten-second request timeout and disables retries. These probes do not simulate slow networks or verify timeout recovery, cancellation, compression, TLS, sniffing or version negotiation.

## JavaScript and additional probes

See [the JavaScript comparison](../README.md#measure-it-yourself) for the official JavaScript client, synthetic catalog and document checks. The [numeric metrics probe](../benchmarks/metrics.mjs) checks 48 aggregation results across four queries, two numeric fields and six metrics. Run it against disposable RustSearch and OpenSearch ports with `node benchmarks/metrics.mjs 19264 19263`. These scripts expect both servers to be running already.

See [the OpenAPI contract test](../README.md#validate-the-openapi-contract-main-only) for schema and grant verification independent of either client. Client compatibility work is tracked in [RS-16](plan.md).
