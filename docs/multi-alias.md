# Read several indexes through one alias

RustSearch is designed as an alternative to OpenSearch for local full-text search.

An administrator can expose separate monthly indexes through one stable
read name on the local writer. Create both physical indexes first. Send
this batch to `POST /_aliases` with `Content-Type: application/json`.

```json
{"actions":[{"add":{"alias":"orders","indices":["orders-jan","orders-feb"],"is_write_index":false}}]}
```

Supply 2 to 16 distinct, exact physical names. The explicit boolean
`false` is mandatory on add. Repeating the same add is safe. Order does
not matter. No patterns, nested aliases, streams, routing or filters.
Only the [single-index form](aliases.md) can opt into writes.

## Read the set

With CLI authentication, grant `read:orders` only if the client may read
every current and future member through that name. Grants on physical
names remain independent. Results identify the physical indexes.

```http
POST /orders/_search
Content-Type: application/json

{"query":{"term":{"sku":"000042"}},"sort":[{"price":"asc"},{"_id":"asc"},{"_index":"asc"}],"size":20}
```

The [sorted multi-index search limits](multi-search.md) apply. Use a
common long sort field with match-all or one exact keyword term. The
window is at most 1,000 hits with a shared 16 MiB source budget. Equal
IDs from different indexes are separate hits. Each request pins one
membership set. Individual indexes can reflect different commit times.

Use `GET /orders/_count` for the combined count. `GET /orders`,
`GET /orders/_mapping` and `GET /orders/_stats/docs` show every member.
Admin alias lookups and CAT indices, aliases and count accept the exact
alias. Global physical counts still count each index once.

Writes, rollover, refresh through the alias, scored search, URL search
options, analysis, document reads, explanations, multi-get and multi-search
cannot use a group. Requests requiring a single target fail rather than
selecting one member. Use a permitted physical name for those operations.

## Replace or remove

Send one batch to `POST /_aliases` to replace the entire expected set.

```json
{"actions":[
  {"remove":{"alias":"orders","indices":["orders-jan","orders-feb"]}},
  {"add":{"alias":"orders","indices":["orders-feb","orders-mar"],"is_write_index":false}}
]}
```

The remove must name the exact current set. A stale remove or invalid add
rejects the entire batch. Single-member edits are refused. To roll back,
swap the two lists. To retire the alias, send just the remove action for
the current set. Every member is protected against index deletion while
referenced. After a lost response check `GET /_alias/orders` before retrying.

Up to 256 aliases, 256 actions per batch and 128 KiB each for the request
and persisted alias table. Existing single-target encodings remain valid.
Remove all groups before downgrading to a release without group support.
Snapshots and restores carry physical indexes only. Recreate aliases on
a restored writer after checking grants. Followers reject alias changes.

Run `node benchmarks/multi-alias.mjs RUST_PORT OPENSEARCH_PORT` on
disposable loopback servers to compare reads, rejected writes, cutover
and rollback using three randomly named indexes.
