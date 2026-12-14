# Bulk writes across indexes

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main, use `POST /_bulk` or `PUT /_bulk` for several existing physical indexes. With authentication enabled these routes require admin authority. Prefer `POST /{index}/_bulk` with a scoped grant for one index. Never escalate after a denial. The published 0.2.0-beta.1 binary only supports scoped bulk.

## Example

Assume a private local server with two existing indexes, each with a long field called `units`. Both locations use the same product ID.

```sh
curl -fsS 'http://127.0.0.1:19264/_bulk?refresh=true' \
  -H 'Content-Type: application/x-ndjson' --data-binary @- <<'NDJSON'
{"index":{"_index":"east","_id":"0042"}}
{"units":11}
{"index":{"_index":"west","_id":"0042"}}
{"units":21}
{"delete":{"_index":"east","_id":"0075"}}
NDJSON
```

## Apply one ingest pipeline on main

Use `POST /_bulk?pipeline=normalize&refresh=true` or the same URL with PUT. First [simulate the named pipeline](ingest.md). RustSearch pins one definition for the whole request. Each index or create action uses that definition before version checks and mapping inference. Deletes pass through unchanged.

- Every action must name an existing physical index. Aliases, streams, import targets, per-item pipeline settings and duplicate index/ID pairs fail the entire request, including when a processor rejects the corresponding document.
- A processor failure or transformed source larger than 1 MiB produces a 400 item at its original position. The previous document and revision remain unchanged. Other valid actions can still succeed.
- All successful transformations share an 8 MiB JSON output budget across indexes, including documents that later fail version or mapping checks. Exceeding it rejects the entire request with HTTP 413 before any index commits, including pending deletes.

## Validation and retries

- Supply one exact `_index` per action. Use each index and ID pair once. Aliases, streams, patterns, automatic index creation and indexes created with an import marker are unsupported here. Use the [import tool](import.md) for a resumable first import.
- Send 1 to 10,000 actions within 8 MiB. End NDJSON with a newline. Each `index` or `create` needs a source line. A `delete` needs an ID and no source line. Use stable IDs to make failures recoverable. The same [version conditions](versions.md) apply as for scoped writes.
- The server checks batch structure and target availability before writing. A missing physical index rejects the request. Individual conflicts or mapping errors can coexist with successful writes in an HTTP 200 response. Inspect each item in request order, including status and error.
- Each index commits independently. There is no cross-index transaction, isolation guarantee or rollback. After a timeout, disconnection or server failure, read each target again before deciding what to retry.

Run `node benchmarks/global-bulk.mjs RUST_PORT REFERENCE_PORT` against disposable loopback servers. The probe creates two temporary indexes on each, checks 17 actions and 15 document states, then removes its pipeline and indexes. RustSearch must return every item in order. In repeated OpenSearch 3.9.0 comparisons, two processor failures on different indexes sometimes traded response positions. For OpenSearch only, the probe reports each such mismatch and checks every failed action by index and ID. Successful actions must always stay in place.
