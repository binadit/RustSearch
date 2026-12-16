# Weight fields in multi_match

RustSearch is designed as an alternative to OpenSearch for local full-text search.

To give a title match more influence than the same word in the description, send this body to `POST /products/_search`.

```json
{
  "query": {
    "multi_match": {
      "query": "boat",
      "fields": ["title^3", "description"]
    }
  }
}
```

The title's contribution to the score is multiplied by three. The description keeps its default weight of one. A weight below one, such as `description^0.5`, reduces the contribution. Other factors such as term frequency and field length still affect ranking. Use `POST /products/_explain/ID` with the same query to inspect an individual score.

## Matching and limits

- Append a caret and a decimal factor from `0.001` through `100` to an explicit text or keyword field, including a mapped virtual `.keyword`. Use one to three digits before the optional decimal point and one to three digits after it. Signs, spaces, scientific notation, non-finite numbers, wildcards and extra carets are unsupported.
- In a weighted list each field may occur only once. The existing limits of 256 fields, 4,096 query bytes and 64 analyzed text tokens apply. Malformed weights fail with HTTP 400. A weight of zero does not disable a field. Omit the field from the list instead.
- Weighting changes scores only. Search, count and explanation use the same matching rules. Explicit field sorting still takes precedence over relevance. A filter context ignores the weight for scoring.
- RustSearch keeps its existing multi_match selection rule. All analyzed text tokens must occur across the selected text fields, and each matching text field contributes to a token's score. A keyword field can also match the complete trimmed query exactly. OpenSearch's default best_fields behavior can differ when a document matches several fields or only some tokens. Compare ranking on a representative corpus before adopting weights.

## Migration and verification

No mapping change or reindex is needed. Leave existing field lists unchanged to retain their scores and eligibility. Upgrade the server before adding weights, since earlier builds treat a suffix like `^3` as part of the name. The embedded Rust equivalent is `Clause::Match(vec!["title^3".into(), "description".into()], "boat".into())`. Single-field `match` and direct `Search.fields` still use literal names.

Run `node benchmarks/field-boost.mjs 19264 19263` against two disposable local servers. Each probe creates and deletes a unique test index. Fourteen comparisons use symmetric text and keyword fields with one matching field per document. They check rank, score ratios against each engine's own unweighted baseline and unchanged counts. Separate checks cover Boolean filters and explanations. The probe does not assume identical absolute scores across engines.

## Give exact matches fixed points

On main, use a single scalar term with `function_score`, a positive
`weight` from 0.001 to 100 and explicit `boost_mode: "replace"`.
For example, give in-stock products two points and preferred brands
five points. An offer matching both conditions scores seven.

```json
{
  "query": {"bool": {"should": [
    {"function_score": {"query": {"term": {"stock": true}}, "weight": 2, "boost_mode": "replace"}},
    {"function_score": {"query": {"term": {"brand": "Nova"}}, "weight": 5, "boost_mode": "replace"}}
  ], "minimum_should_match": 1}}
}
```

The weight replaces the term score, independent of document frequency.
Matching scoring clauses add their points. Keep mandatory restrictions in
`bool.filter`. A filter never adds points. Use a keyword field for an
exact brand and a boolean field for stock. Weights use single precision.
The public Rust enum adds `Clause::WeightedTerm`. Update exhaustive
matches when rebuilding a client.

The field boost probe also checks scores, counts, filters, absent terms
and an explanation. Other boost modes, function arrays, decay functions,
scripts and custom BM25 parameters remain unsupported.
