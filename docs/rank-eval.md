# Measure search quality with rated documents (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

`POST /{index}/_rank_eval` runs queries and compares their first hits with ratings that you give per document. Use it to see whether a changed query or analyzer finds better answers. `GET` with the same body works too. It needs a read grant for the index.

```json
{
  "requests": [
    {"id": "printers", "request": {"query": {"match": {"subject": "printer"}}},
     "ratings": [{"_index": "tickets", "_id": "a", "rating": 2}, {"_index": "tickets", "_id": "b", "rating": 0}]}
  ],
  "metric": {"precision": {"k": 5}}
}
```

`metric_score` is the mean over all requests. `details` has the score, the hits with their rating and the documents without one per request. No document content is returned.

| Metric | Score of one request |
| --- | --- |
| `precision` | Relevant hits divided by all hits in the first `k`. With `ignore_unlabeled` hits without a rating do not count. |
| `recall` | Relevant hits in the first `k` divided by all documents rated as relevant. |
| `mean_reciprocal_rank` | 1 divided by the position of the first relevant hit, or 0. |
| `dcg` | Sum of (2^rating - 1) / log2(position + 1). With `normalize` divided by the best possible order of the ratings. |

`k` is 1 through 1000 and 10 by default. A rating of `relevant_rating_threshold` or higher is relevant, by default 1. It does not apply to `dcg`.

## Limits

- One index, or an alias with one index behind it. `_index` in a rating is the name of the physical index. Another name returns 400, because it could never match. OpenSearch accepts it and scores the document as unrated.
- 1 to 32 requests, each with one `query` and at most 1000 ratings from 0 through 100. A document is rated once per request. The body is limited to 1 MiB.
- A failure fails the whole request: 400 for a query that does not fit the index and 404 for a missing index. OpenSearch answers 200 with the error under `failures`, and with the score `NaN` when nothing is left. `failures` is always empty here.
- `expected_reciprocal_rank`, search templates, several indexes and other search options return 400.
- Filter and view grants cannot use this route.

A few rated queries say little about all others. Keep the ratings fixed while you compare, and rate the documents in `unrated_docs` first, since most metrics treat them as not relevant.

## Evidence

Unit tests compare each metric with values computed by hand. `server/tests/rank_eval.rs` checks aliases, the response and 18 refusals. `node benchmarks/rank-eval.mjs RUST_PORT [OPENSEARCH_PORT]` computes 44 scores itself from the order of an ordinary search and compares them with the answers for eleven metric settings. It passed on main and on OpenSearch 3.9.0.
