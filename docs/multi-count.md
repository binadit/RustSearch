# Count documents across indexes

RustSearch is designed as an alternative to OpenSearch for local full-text search.

An administrator can count matching documents in 2 to 16 local physical
indexes. Supply their exact names separated by commas in the request path.
A percent-encoded comma (`%2C`) also works. Examples for two monthly indexes:

```http
GET /orders-jan,orders-feb/_count
```

```http
POST /orders-jan,orders-feb/_count
Content-Type: application/json

{"query":{"term":{"sku":"blue"}}}
```

GET and POST use the same optional JSON body as a single-index count.
Without a query, the response counts all documents. The same document ID
in both indexes counts twice. Each physical index contributes one local
shard to the response. For example, one match per index gives:

```json
{"count":2,"_shards":{"total":2,"successful":2,"failed":0}}
```

The server validates the complete target list before running the first
search. Duplicate names, empty entries, wildcards, extra URL parameters
and unsupported query options return HTTP 400. Missing physical indexes,
including names that only exist as aliases or data streams, return 404.
A scoped token receives 403 even when it can read every index separately.
Run with authentication enabled to enforce administrator access.

One worker visits the readers in request order and checks for cancellation
through the regular search path. The catalog read lock blocks index deletion
and replacement during the request. Document writes can still become visible
between counts, so the total is not an atomic snapshot. A query incompatible
with any target mapping fails the whole request. No partial total is returned.

## Local comparison

Use only disposable loopback servers with one primary shard per index.
The command below runs an authenticated private RustSearch process and an
optional second server on port 19263. It checks all documents, a filter,
a missing target, and CLI token restrictions with literal and encoded commas.
It cleans up its own randomly named indexes and temporary access file.

```sh
cargo build --locked -p rustsearch-server
node benchmarks/multi-count.mjs --private target/debug/rustsearch 19263
```
