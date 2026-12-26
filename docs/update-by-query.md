# Rewrite the documents that match a query (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

`POST /{index}/_update_by_query` writes every document of one physical index that matches a query again. Without a script each source stays as it is and gets a new version. With a script it changes one long field:

```sh
curl -sS -X POST 'http://127.0.0.1:19264/tickets/_update_by_query?refresh=true' \
  -H 'Content-Type: application/json' \
  -d '{"query":{"term":{"team":"west"}},"script":{"source":"ctx._source.priority += params.delta","lang":"painless","params":{"delta":1}}}'
```

The body may hold `query`, `max_docs` and `script`. Without a body or query every document matches. The reply has the OpenSearch shape: `total`, `updated`, `batches`, and `deleted`, `version_conflicts` and `noops` always 0.

## Script

The only accepted script is `ctx._source.FIELD += params.delta` with an integer `delta` and optionally `"lang":"painless"`, the same statement as a [single increment](increment.md). The field must be mapped as `long` and hold one integer in every matching document. RustSearch recognizes the statement and evaluates no code. Other statements, languages, parameters or `script` as a string return 400.

## Guarantees and limits

- The request holds the write guard of the index from the search to the last batch, so no other write runs in between and no version conflict can occur. Other writes to the index wait.
- Every new source is computed before the first batch is written. A document without the field, with a different value type or one that would overflow refuses the whole request with 400, and nothing is written.
- One request rewrites at most 10000 documents. When more match and `max_docs` is absent, it returns 400 and writes nothing. `max_docs` may be given in the body or the URL, not both.
- `scroll_size` sets the batch size, 1000 by default. `conflicts` is accepted, and on main `wait_for_completion=false` continues as a [task](tasks.md). Slices, throttling, `pipeline`, `q` and other script forms are refused.
- Needs both `read:INDEX` and `write:INDEX` on one token, or admin. Aliases and data streams refuse the request.
- Through a [shard router](shards.md) every shard gives these guarantees for its own documents only. `max_docs` is refused there.
- Each batch is published separately. After a 5xx a part of the batches can be written: read the documents before repeating an increment.

## Evidence

`server/tests/update_by_query.rs` checks increments, plain rewrites with new versions, a missing body, `max_docs` in both places, `scroll_size`, 12 refused bodies without writing and the 10000 limit. `node benchmarks/update-by-query.mjs target/debug/rustsearch` checks grants, 31 refusals without writing, increments across batches, a range query, an overflow and a restart. A deliberate defect that ignored script errors made it fail. `node benchmarks/document-reference.mjs RUSTSEARCH_PORT OPENSEARCH_PORT` compares an increment, a plain rewrite, `max_docs`, versions, the reply shape and a missing index with fixed expectations. It passed on main and on the official OpenSearch 3.9.0 container image. OpenSearch also runs other Painless scripts, tasks and slices.
