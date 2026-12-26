# Give matches a fixed score or take the best of several (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Both forms work wherever a query or a clause of a [bool](bool.md) is
accepted, in search, count, multi-search, explain and the changes by query.

## constant_score

```json
{"query": {"constant_score": {"filter": {"term": {"team": "west"}}, "boost": 2.5}}}
```

Every document that matches `filter` scores `boost`, which is 1 when absent.
Use it to add fixed points for a property next to a text score:

```json
{"query": {"bool": {
  "must": {"match": {"subject": "printer"}},
  "should": {"constant_score": {"filter": {"term": {"open": true}}, "boost": 2}}
}}}
```

## dis_max

```json
{"query": {"dis_max": {
  "queries": [{"match": {"subject": "printer"}}, {"match": {"body": "printer"}}],
  "tie_breaker": 0.3
}}}
```

A document matches when one of the queries does. It scores as its best
query, plus `tie_breaker` times the score of each other query that matches.
The default of 0 counts the best one only. A `bool` with `should` adds all
scores, so there a document with a weak match in two fields can pass one with
a strong match in a single field.

## Limits

- `boost` from 0 to 100, `tie_breaker` from 0 to 1 and 1 to 32 queries.
- Each form counts as a level and a clause like an inner `bool`, with at most
  5 levels and 32 clauses in all.
- They hold the clauses that an inner `bool` accepts, so no prefix, wildcard,
  regexp, fuzziness, slop, nested, geo or relation clause. Those return 400.
- `filter` is one query. For several conditions use a `bool`.
- No `boost` on `dis_max`, no `_name` and no `boosting` query.
- A token with a [filter or view grant](rotation.md) gets 403 for both.

## Evidence

`node benchmarks/score-forms.mjs PORT [OPENSEARCH_PORT]` loads 240 generated
rows. 24 combined queries must return exactly the IDs that the rows predict, and each
of 3,107 scores must follow from the fixed values or from the scores of the
separate queries. 23 malformed requests or requests over a limit return 400.
`core/tests/nested_bool.rs` checks the limits without the parser of the
server. The comparison with a running OpenSearch has not been run yet.
