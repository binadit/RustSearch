# Python transport and interruption checks

The [transport probe](../benchmarks/transport.py) uses the official synchronous and asynchronous OpenSearch Python clients. It starts a disposable RustSearch CLI on loopback with temporary credentials, a fresh data directory and one randomly named index. The test only accepts a local executable. It never needs a running service or access to existing indexes.

## Run the probe

Use the current `main` build and Python 3.11 or later on Unix. The tested versions are Python 3.14.7, `opensearch-py` 3.2.0 and `aiohttp` 3.14.5. The asynchronous client needs the optional `async` dependencies. These packages are only used by the test. From the repository root:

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
| Write an actual gzip-compressed JSON body using `http_compress=True` | HTTP 400, `RequestError`, `illegal_argument_exception` with reason `malformed JSON`. A follow-up existence check finds no document. |
| Search with an unsupported query | HTTP 400, `RequestError` with the structured type `illegal_argument_exception`. |
| Send a two-item multi-search with a valid query followed by a sort on an unknown field | The client returns the batch normally. The two item statuses are 200 and 400. The second item carries an error object. |

Leave request compression disabled. The gzip check demonstrates rejection of a compressed body by the JSON parser. It does not establish explicit handling of `Content-Encoding`, a 415 response, response compression or negotiation of other encodings.

## Interruption points

Two one-shot loopback connections make failure timing repeatable without loading the server. Each relay accepts one synthetic PUT from the asynchronous client, verifies its fixed path and forwards the body to RustSearch using the temporary bearer token. No retries are allowed. Each scenario has a 15-second safety deadline.

1. **Cancelled upload.** The relay forwards all but the last byte while preserving the original content length. It cancels the client task, observes `CancelledError` and the client connection closing, then closes the incomplete upstream request. A direct read confirms the document is absent and the initial document count is unchanged.
2. **Lost acknowledgement.** The relay forwards the complete request and receives HTTP 201 from RustSearch. It withholds that response until the Python client raises `ConnectionTimeout` at its one-second deadline. A separate direct read verifies the exact source and the incremented count. For this test to pass, the write must finish before the client deadline.

A write timeout leaves the outcome uncertain. Use stable IDs and check the stored document before retrying. These scenarios test incomplete uploads and lost replies. They do not demonstrate interruption of an executing search, rollback of completed work or a server-side query deadline. The server has separate Rust tests for admission queue cancellation and for stopping a multi-search between individual searches.
