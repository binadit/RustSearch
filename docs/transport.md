# Python transport and interruption checks

RustSearch is designed as an alternative to OpenSearch for local full-text search.

The [transport probe](../benchmarks/transport.py) uses the official synchronous and asynchronous OpenSearch Python clients. It starts a disposable RustSearch CLI on loopback with temporary credentials, a fresh data directory and one randomly named index. The test only accepts a local executable. It never needs a running service or access to existing indexes.

## Run the probe

Use the current `main` build and Python 3.11 or later on Unix. The tested versions are Python 3.14.7, `opensearch-py` 3.2.0 and `aiohttp` 3.14.5. The asynchronous client needs the optional `async` dependencies. These packages are only used by the test. Run these commands from the repository root.

```sh
cargo build --locked -p rustsearch-server
python3.14 -m venv target/pythonclient
target/pythonclient/bin/python -m pip install 'opensearch-py[async]==3.2.0' 'aiohttp==3.14.5'
target/pythonclient/bin/python -B benchmarks/transport.py target/debug/rustsearch
```

The Python probe is optional and separate from the default Rust checks. The [standard client probe](clients.md) covers retrieval, conflicts and authorization.

## Direct requests

| Operation | Expected result |
| --- | --- |
| Label plain JSON as gzip | Without credentials the CLI returns 401. A valid read token on the write path returns 403. An authorized writer receives 400. No index is created. |
| Request an unsupported encoding (`br`) | HTTP 415. |
| Enable `http_compress=True` | A compressed write preserves the source exactly. Compressed JSON search and NDJSON multi-search each find one document. |
| Search with an unsupported query | HTTP 400, `RequestError` with the structured type `illegal_argument_exception`. |
| Send a two-item multi-search with a valid query followed by a sort on an unknown field | The client returns the batch normally. The two item statuses are 200 and 400. The second item carries an error object. |

## Request compression on main

The CLI authenticates API requests before decoding. Send a single gzip member with `Content-Encoding: gzip`. Missing encoding and `identity` use the ordinary request path. Repeated headers, stacked encodings and unsupported encodings return HTTP 415. Truncated gzip, checksum failures, appended bytes and concatenated members return HTTP 400. Keep gzip disabled with the published `0.2.0-beta.1` binary.

Both the wire body and expanded payload must fit the route limit. Oversize requests return HTTP 413. The limits are 16 KiB for `/_reindex`, 64 KiB for index analysis, 128 KiB for `/_aliases` and named index templates, 1 KiB for `/_alias/{name}` and the template list, 1 MiB for multi-search and 8 MiB for ordinary document, bulk and search requests.

Each router permits four gzip uploads or decompressions at a time. A fifth simultaneous request receives HTTP 429 immediately. A gzip upload has 30 seconds to supply the compressed body, otherwise HTTP 408. The server verifies the stream in a blocking worker before dispatching to the normal handler. These limits are separate from the query queue and do not impose an execution deadline on searches.

## Interruption points

Two one-shot loopback connections make failure timing repeatable without loading the server. Each relay accepts one synthetic PUT from the asynchronous client, verifies its fixed path and forwards the body to RustSearch using the temporary bearer token. No retries are allowed. Each scenario has a 15-second safety deadline.

1. **Cancelled upload.** The relay forwards all but the last byte while preserving the original content length. It cancels the client task, observes `CancelledError` and the client connection closing, then closes the incomplete upstream request. A direct read confirms the document is absent and the initial document count is unchanged.
2. **Lost acknowledgement.** The relay forwards the complete request and receives HTTP 201 from RustSearch. It withholds that response until the Python client raises `ConnectionTimeout` at its one-second deadline. A separate direct read verifies the exact source and the incremented count. For this test to pass, the write must finish before the client deadline.

A write timeout leaves the outcome uncertain. Use stable IDs and check the stored document before retrying.

## Active search cancellation

On main, when the HTTP server drops a request after a disconnect, the blocking worker can stop an active `_search`, `_count` or `_msearch` scan. The worker holds its admission slot until it exits. An interrupted scan returns no partial totals. Writes that have started can still commit.

The core checks between segments, every 256 scored candidates or each block of unscored candidates, before reading hits and during aggregation. Embedded callers can pass a callback to `Index::search_checked` and handle `Error::Cancelled`. The regular `Index::search` uses the standard collector.

Two separate tests cover the handoff. Run them from the repository root.

```sh
cargo test --locked -p rustsearch-server --lib disconnect_stops_an_active_worker
cargo test --locked -p rustsearch-core --test cancel
```

The loopback test closes a real TCP connection after a test worker starts, waits for its cancellation signal and reuses the only slot. The core tests interrupt a single-segment scan and aggregation work, then compare uninterrupted results with the standard path. A proxy may keep the upstream request alive after a client disconnects. Scorer setup, individual reads, sorting, merging and JSON encoding can delay cancellation. There is no hard deadline or task cancellation endpoint.

## Response compression

On main, send `Accept-Encoding: gzip` to allow compressed JSON replies independently of request compression. Check `Content-Encoding` before decoding. Many HTTP clients already decode automatically. Responses eligible for compression include `Vary: Accept-Encoding`.

- Four dedicated encoding slots serve successful JSON replies. With identity allowed, a reply stays plain below 1 KiB, above 16 MiB, when compression does not save bytes or when all slots are busy.
- To require gzip on reads, send `Accept-Encoding: gzip, identity;q=0`. Small JSON results can then use gzip. Expect HTTP 429 on encoder saturation and 406 when encoding is not possible within the size limits. A write requiring gzip is rejected with 406 before execution. Allow identity on writes.
- HEAD, dashboard, snapshot, replication and error responses bypass compression. The server does not implement Brotli or zstd.

Run `node benchmarks/response-gzip.mjs RUST_PORT REFERENCE_PORT` on disposable local servers. Each server gets a temporary index and one document with repetitive Unicode text. The probe checks the original source after decoding both direct retrieval and search responses, with gzip, explicit identity and no encoding preference. Compression ratios depend on the data.
