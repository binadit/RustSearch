# Explain one search result

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main, use `GET` or `POST /{index}/_explain/{id}` to check a single document against the same Query DSL used by search. Supply one JSON object with a required `query` field. POST is convenient for clients that cannot send GET bodies. Use read access to the index. A read replica can answer using the last snapshot it installed.

For example, given an existing text field `subject` and document `a`, try this request.

```sh
curl -sS http://127.0.0.1:19264/tickets/_explain/a \
  -H 'Content-Type: application/json' \
  -d '{"query":{"match":{"subject":"printer"}}}'
```

| Outcome | HTTP | Response |
| --- | --- | --- |
| Document matches | 200 | `matched: true` and an explanation tree |
| Document exists but fails the query | 200 | `matched: false`, explanation value zero and a generic non-match description |
| Document absent or deleted | 404 | `_index`, `_id` and `matched: false`, without an explanation |
| Index absent | 404 | Index error |
| Missing query, unknown fields or unsupported options | 400 | Request error |

Use `matched` to decide inclusion. A filter-only match can score zero. Each explanation node reports a numeric `value`, a `description` and a `details` array. Leaves have empty arrays. Some Tantivy explanations also include `context`. The response excludes `_source`, but descriptions can contain search terms. Treat the response as sensitive.

The explanation describes query relevance on one committed reader. Queries using an explicit sort can show a different score in the search hit. Concurrent writes or a replica refresh can also change the result between requests. The endpoint rejects paging, sorting, aggregations, source retrieval and URL parameters. It does not report a separate reason for every failed clause.

## Check against OpenSearch

Run `node benchmarks/explain.mjs RUST_PORT OPEN_PORT` using two disposable local servers. Each receives its own temporary index. The test exercises match, phrase, filter-only and combined queries for a matching, non-matching and missing document with both HTTP methods. It compares each explanation against **that engine's own search score** and checks missing-query rejection. Exact scores and description text can differ across engines. The initial comparison passed 24 cases plus the invalid request on both the main build and OpenSearch 3.9.0.
