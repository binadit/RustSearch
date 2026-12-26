# Fixed scores, best scores, boosts and a later filter (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

The first three forms work wherever a query or a clause of a [bool](bool.md) is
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

## boost

```json
{"query": {"bool": {"should": [
  {"match": {"subject": {"query": "printer", "boost": 3}}},
  {"match": {"body": "printer"}}
]}}}
```

`boost` multiplies the score of `match`, `multi_match`, `match_phrase`,
`term`, `terms`, `range`, `ids`, `exists` and `match_all`. It never changes
which documents match. In `terms` it stands next to the field:
`{"terms": {"team": ["west", "east"], "boost": 2}}`.

## post_filter

```json
{
  "query": {"match": {"title": "shoe"}},
  "post_filter": {"term": {"color": "red"}},
  "aggs": {"colors": {"terms": {"field": "color"}}}
}
```

The hits and their total are red shoes only. The aggregation still counts all
shoes per color, so a page can show the numbers behind the other choices. The
filter adds no score. It takes any query except fuzziness and
`match_bool_prefix`, and works with sorting, paging, collapse and through a
[shard router](shards.md).

## Limits

- `boost` from 0 to 100, not together with `rustsearch_bm25` or a positive
  `slop`, and not on patterns, fuzziness, `bool` or `dis_max`.
- `tie_breaker` from 0 to 1 and 1 to 32 queries.
- `constant_score` and `dis_max` each count as a level and a clause like an inner `bool`, with at most
  5 levels and 32 clauses in all.
- Those two hold the clauses that an inner `bool` accepts, so no prefix, wildcard,
  regexp, fuzziness, slop, nested, geo or relation clause. Those return 400.
- `filter` is one query. For several conditions use a `bool`.
- No `_name` and no `boosting` query. `post_filter` works in a search and a
  multi-search of one index, not in a point in time, scroll or multi-index search.
- A token with a [filter or view grant](rotation.md) gets 403 for
  `constant_score`, `dis_max` and `post_filter`. It can use `boost`.

## Evidence

`node benchmarks/score-forms.mjs PORT [OPENSEARCH_PORT]` loads 240 generated
rows. 51 combined queries must return exactly the IDs that the rows predict, and each
of 6,151 scores must follow from the fixed values or from the scores of the
separate queries. A later filter must change the hits and not the counts. 35 malformed requests or requests over a limit return 400.
`core/tests/nested_bool.rs` checks the limits without the parser of the
server. The comparison with a running OpenSearch has not been run yet.
