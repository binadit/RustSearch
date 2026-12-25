# Query validation (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

`GET` or `POST /{index}/_validate/query` tells whether a query would run, without returning documents or a count:

```sh
curl -sS 'http://127.0.0.1:19264/tickets/_validate/query?explain=true' \
  -H 'Content-Type: application/json' \
  -d '{"query":{"range":{"minutes":{"gte":"soon"}}}}'
```

- The answer has HTTP status 200 in both cases. Read `valid`. It is true exactly when `_count` on the same name accepts the same body.
- A body that is refused before any index is asked returns only `{"valid":false}`. Examples are malformed JSON, an unknown query and a search option such as `size`. With `explain=true` the reason is in `error`.
- Otherwise `_shards` counts the physical indexes that were asked. With `explain=true` there is one row per index in `explanations`, with `error` on a refusal.
- An alias or data stream is valid only when every physical index behind it accepts the query. Needs a read grant for the name. Unknown names return 404.
- `/_validate/query` asks every physical index. It requires admin access and takes no URL options.
- No body means `match_all`. The object `{}` without a query returns 400, unlike in `_count`. The body limit is 64 KiB.

## Differences from OpenSearch

- `valid` describes this server. A query that OpenSearch supports and RustSearch does not is reported as not valid.
- A field that the mapping does not contain makes the query invalid here. OpenSearch accepts it and matches nothing.
- With `explain=true` an accepted query has no `explanation` text, because the Lucene form of the query does not exist here.
- Other options such as `rewrite`, `all_shards`, `q` or `ignore_unavailable` return 400. Lists of indexes and wildcards are not resolved.

## Evidence

`server/tests/validate.rs` compares 14 bodies with the outcome of `_count` and checks an alias over two mappings that disagree. `server/tests/auth.rs` checks the grants. `node benchmarks/validate-query.mjs PORT [SECOND_PORT]` checks 10 accepted and 9 refused queries and the empty object with fixed expectations. It passed on main and on the official OpenSearch 3.9.0 container image. That comparison found the different answer to `{}`, which main first accepted.
