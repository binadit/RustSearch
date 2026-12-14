# Two-token phrase proximity

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main, use a positive integer `slop` to allow a short gap or a reversal in a text field. For example, send this body to `POST /boats/_search`.

```json
{"query":{"match_phrase":{"title":{"query":"blue boat","slop":2}}}}
```

| Indexed title | Minimum slop |
| --- | ---: |
| blue boat | 0 |
| blue speed boat | 1 |
| boat blue | 2 |
| boat speed blue | 3 |
| ["blue", "boat"] | Never |

With positive slop, tokens must occupy distinct positions in one text value. Reversing the tokens costs two moves plus the gap. A repeated query such as `blue blue` requires two occurrences. The score for the clause is `1 / (1 + minimum cost)`. Lucene relevance scores can differ.

## Bounds

- Omitting slop or using 0 retains the original phrase implementation, including its 64-token limit. The shorthand string form also uses that implementation.
- Slop 1 through 8 requires two consecutive tokens after analysis of the query on a text field. Inspect the tokens with `_analyze` if unsure. The original 4096-byte query limit applies.
- One positive-slop clause per search. Before other filters, at most 10,000 documents containing both terms (one occurrence for a repeated term) and 16 MiB of their stored JSON sources. RustSearch returns HTTP 400 on overflow. A smaller result page cannot reduce that work.
- RustSearch checks each candidate with the field tokenizer on the same reader generation. This extra work prevents cross-value matches and accidental reuse of a token position. In the 16-document fixture, raw Tantivy 0.26.2 slop 1 returned all 16 documents for `blue blue`, while OpenSearch 3.9.0 returned five. Slop 1 also matched the split array for `blue boat` in raw Tantivy.

## Reproduce

Run `node benchmarks/phrase.mjs 19264 19263` against two disposable local servers. Each run creates and removes its own random index. Eleven cases check IDs, explicit numeric sort order, total hits and counts, including the eight-word boundary, repeated words, reversal and arrays. The probe does not compare scores or claim parity for other tokenizers.
