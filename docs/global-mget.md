# Multi-get across local indices

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Send JSON with either `POST /_mget` or `GET /_mget`. POST works with clients
that cannot send a body on GET. The CLI requires an **admin** bearer token
when an auth file is configured. A scoped reader should use
`POST /catalog/_mget` with `{"ids":["a","b"]}` for one authorized index.

```json
{
  "docs": [
    {"_index":"catalog","_id":"a"},
    {"_index":"prices","_id":"a"},
    {"_index":"catalog","_id":"a"}
  ]
}
```

The response contains a `docs` array in request order, including duplicates.
Each item identifies its physical `_index` and `_id`.

- A hit has `found: true`, `_source`, `_version` and, where available,
  `_seq_no` and `_primary_term`.
- An absent document in an existing index has `found: false`.
- An unknown index has an item-level `error` with `type` set to
  `index_not_found_exception`, plus `reason` and `index`.
  Both kinds of misses preserve the batch HTTP 200 status.

Physical names and single-target read aliases are supported. Alias targets
are resolved together before the first read. Concurrent document updates
can still become visible between reads. No cross-index transaction is implied.

Use 1–256 items with explicit string names and IDs. No wildcards, projection,
routing, version predicates or query parameters. Invalid items or a serialized
response exceeding 16 MiB fail the request with HTTP 400. Exhausted admission slots may return HTTP 429.

Run `node benchmarks/global-mget.mjs PORT [SECOND_PORT]` against disposable
unauthenticated loopback servers to compare both methods, two indices, a read
alias, a duplicate, a missing document and a missing index. Each run creates
fresh names and removes its alias and created indices in cleanup.
