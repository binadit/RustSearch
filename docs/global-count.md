# Count matching documents on one server

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `GET /_count` for the total number of live documents on the local server.
With CLI authentication, both GET and POST require an admin token. Embedded
applications that supply their own authorization must mark non-admin
requests with `ScopedGrant`. For scoped access, use `GET /orders/_count`
with a read grant for that name.

Both methods accept an optional JSON body. For example, count a specific
document ID wherever it occurs.

```http
POST /_count
Content-Type: application/json

{"query":{"ids":{"values":["order-42"]}}}
```

If that ID occurs in one ordinary index and two generations of a stream,
and these are the only readers, the result is

```json
{"count":3,"_shards":{"total":3,"successful":3,"failed":0}}
```

Each ordinary physical index and each live backing generation contributes
one local shard, including empty readers. Aliases contribute none. Sealed
generations count until retired. Offline data and deleted documents are
excluded. On a follower the count reflects its local snapshot, which may
lag the writer.

## Limits

- Up to 32 live readers. The server pins catalog membership and processes
  readers sequentially. Concurrent writes can become visible between
  readers. There is no shared transaction across indexes.
- The body may contain only the same `query` supported by an index count.
  An empty body or `{}` counts all live documents. No URL options or HEAD.
  The wire and decompressed body limits are each 65,536 bytes.
- An incompatible query on any reader or an unavailable stream fails
  the request without a partial result. For fields mapped in only a
  subset of indexes, use [explicit targets](multi-count.md).
- Global counts share [worker admission](admission.md) with other searches.
  A full queue or wait timeout returns HTTP 429. Cancellation is checked
  between readers and within the search engine.

## Comparison

Run `node benchmarks/global-count.mjs RUST_PORT OPENSEARCH_PORT` on idle
disposable loopback servers. The probe measures the initial totals,
creates randomly named fixtures, checks duplicate IDs across rollover,
removes its fixtures and verifies that totals return to baseline.
RustSearch keeps retired stream data offline in the disposable directory.
