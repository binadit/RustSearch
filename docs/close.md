# Close an index

RustSearch is designed as an alternative to OpenSearch for local full-text search. On main, an index that nobody uses for a while can be closed. Its files stay on disk, but it holds no open reader or writer and no longer counts towards the limit of 32 open indexes. A server keeps up to 256 closed indexes.

```sh
curl -fsS -X POST "$base/orders-2024/_close"
```

```json
{"acknowledged":true,"shards_acknowledged":true,"indices":{"orders-2024":{"closed":true}}}
```

Closing waits for requests that still use an index. When it answers, every earlier write is stored and every later request for the index gets HTTP 400 with type `index_closed_exception`. That includes reading its mapping, settings and statistics. `_mget` and `_msearch` report the same type for the item and answer the others. A global `_bulk` that names a closed index is refused as a whole. Points in time on the index end. The index stays closed after a restart. Closing it again answers `"shards_acknowledged":false` with an empty `indices` object and changes nothing.

`HEAD /{index}` still answers 200, and nothing else can take the name. `GET /_resolve/index/*` lists closed indexes with the attribute `closed`. Lists of open indexes, such as `_cat/indices`, `_mapping` and `_stats`, leave them out.

```sh
curl -fsS "$base/_resolve/index/*"
curl -fsS -X POST "$base/orders-2024/_open"
```

Opening restores the same documents, versions, revisions and [write block](block.md). It returns HTTP 400 when 32 indexes are open. If the files cannot be read, the index stays closed and the server keeps running, while an open index with the same damage stops the server at its next start. [Check the index](verify-index.md) with the server stopped before you try again.

`DELETE /{index}` removes a closed index as well.

## Limits

Both requests need admin access, one exact index name, no options and no body. Remove an alias before you close its target. A data stream and its backing indexes cannot be closed. A follower, a server that publishes snapshots, a [write group](cluster.md) and a [shard router](shards.md) refuse both requests, and the first three do not start on a directory with a closed index. Open it on a standalone server first.

Versions without this feature do not know the mark and open the index at startup. They refuse to start with more than 32 indexes, closed ones included.

`node benchmarks/closed.mjs PORT` checks this on a disposable server. It has run on RustSearch only. A comparison with OpenSearch is still to be done.
