# Bulk writes across indexes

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

## Validation and retries

- Supply one exact `_index` per action. Use each index and ID pair once. Read aliases, patterns, automatic index creation and indexes created with an import marker are unsupported here. Use the [import tool](import.md) for a resumable first import.
- Send 1 to 10,000 actions within 8 MiB. End NDJSON with a newline. Each `index` or `create` needs a source line. A `delete` needs an ID and no source line. Use stable IDs to make failures recoverable. The same [version conditions](versions.md) apply as for scoped writes.
- The server checks batch structure and target availability before writing. A missing physical index rejects the request. Individual conflicts or mapping errors can coexist with successful writes in an HTTP 200 response. Inspect each item in request order, including status and error.
- Each index commits independently. There is no cross-index transaction, isolation guarantee or rollback. After a timeout, disconnection or server failure, read each target again before deciding what to retry.

Run `node benchmarks/global-bulk.mjs RUST_PORT REFERENCE_PORT` against disposable loopback servers. The probe creates two temporary indexes on each, checks ten ordered actions and ten stored document states, then removes those indexes.
