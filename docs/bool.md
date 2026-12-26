# Combine conditions with bool inside bool (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

A `bool` query accepts another `bool` wherever it accepts a clause. This
expresses alternatives of conjunctions, exclusions of whole expressions
and the other combinations that one flat list cannot.

```json
{
  "query": {
    "bool": {
      "must": {"match": {"subject": "printer"}},
      "filter": [
        {"bool": {"should": [
          {"term": {"owner.team.keyword": "IT West"}},
          {"bool": {"must": [
            {"term": {"open": true}},
            {"range": {"minutes": {"gte": 60}}}
          ]}}
        ]}}
      ],
      "must_not": {"bool": {"filter": [
        {"term": {"device": "scanner"}},
        {"range": {"minutes": {"lt": 5}}}
      ]}}
    }
  }
}
```

This finds printer tickets that are either from IT West or open for an
hour or more, except scanner tickets under five minutes.

## Rules

- An inner `bool` takes `must`, `filter`, `should`, `must_not` and
  `minimum_should_match` with the meaning they have on the outside. Without
  `must` or `filter`, one `should` clause has to match. With only
  `must_not`, it matches every other document. An empty `bool` matches
  every document.
- A `bool` under `filter` or `must_not` adds no score. Under `must` or
  `should` the scores of its own `must` and `should` clauses are added.
- `match_none` matches no document. It is accepted on every level.
- Search, count, multi-search, explain and
  [delete by query](delete-by-query.md) accept the same queries.

## Limits

- At most 5 levels of `bool`, the outermost one included.
- At most 32 clauses and 256 match fields over all levels. Every inner
  `bool` counts as one clause.
- Below the outermost level only `match`, `multi_match`, `match_phrase`
  without slop, `term`, `terms`, `range`, `ids`, `exists`, `match_all`, `match_none`
  and `bool` are accepted. Prefix, wildcard, regexp, fuzziness,
  `match_bool_prefix`, `rustsearch_bm25`, positive slop, `function_score`,
  `nested`, `geo_distance` and relation clauses stay on the outermost
  level, where their own limits are counted. Each returns 400 inside an
  inner `bool`.
- No `boost` on a `bool` itself, only on [its clauses](score-forms.md#boost).
  No `_name` or `adjust_pure_negative`. No `boosting`
  query. [exists](search-forms.md), [constant_score and
  dis_max](score-forms.md) are accepted on every level. The last two count
  as a level and a clause like an inner `bool`.
- A token with a [filter grant](rotation.md#restrict-one-token-to-documents-with-one-field-value)
  can send one flat `bool` only. An inner `bool` and `match_none` return
  403 for it.

## Evidence

`node benchmarks/nested-bool.mjs target/debug/rustsearch` loads 630
generated rows into a disposable loopback server. 19 queries, up to four
levels deep, must return exactly the IDs that the same logic selects from
the rows in the check itself, from search and from count. It also
compares scores with and without an inner `bool`, deletes by a nested
query, requires 400 for 20 queries over a limit and 403 for a filter
grant. `core/tests/nested_bool.rs` checks the same limits through the
library, without the server's parser.

Eleven deliberate defects in a scratch build were each caught by one of
the two checks, except an unlimited depth in the parser alone, which the
engine's own limit still refuses.

Not compared with a running OpenSearch. Scores of nested clauses were
only compared with RustSearch's own flat queries.
