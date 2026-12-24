# Add fields to a mapping

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main, an administrator can add fields to the strict mapping of one physical index with `PUT` or `POST /{index}/_mapping`, or the same on `/{index}/_mappings`:

```json
{"properties": {"stock": {"type": "long"}, "title": {"type": "text"}}}
```

The reply is `{"acknowledged": true}`. New documents may then use the fields, and stored documents keep their source, versions and revisions. Field definitions use the same types and limits as [index creation](../README.md#index-and-search-json-in-three-requests).

- A field given again with its current type is accepted and changes nothing, as are `{}` and empty `properties`.
- A different type for an existing field returns HTTP 400 `illegal_argument_exception`. The whole request is refused, so no other field of it is added.
- Other members such as `dynamic`, `_source` or a `mappings` wrapper return HTTP 400.
- An unknown index returns HTTP 404 `index_not_found_exception`.

## How it is stored

The server copies the index into a new generation with the wider schema and switches to it with one atomic CURRENT update, the same way it grows an automatically mapped index. Reads use the previous generation until the switch. The first change of an index created with explicit mappings moves it to a generation directory and leaves the original files beside it, so its disk use roughly doubles until it is reindexed. Later changes reclaim the superseded generation.

## Limits

- Admin only. Scoped write grants get 403.
- Refused for aliases, data streams and their backing indexes, import indexes, followers and members of a write group. A data stream changes through its index template.
- A field cannot be removed or change type. Reindex into a new index for that.
- With the transaction log, a pending unconfirmed batch must be resolved by a restart first.

## Evidence

`server/tests/put_mapping.rs` adds fields, checks documents, revisions and searches on the new fields, refuses a type change and six malformed requests without changing the mapping, reopens the catalog, refuses aliases and streams, and keeps a translog server consistent across reopen. `server/tests/auth.rs` checks that scoped grants are refused. `node benchmarks/document-reference.mjs RUSTSEARCH_PORT OPENSEARCH_PORT` adds fields, repeats one, refuses a type change and a missing index, and searches the new fields with fixed expectations. It passed on main and on the official OpenSearch 3.9.0 container image. OpenSearch also accepts aliases, data streams and dynamic settings here.
