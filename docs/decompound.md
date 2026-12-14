# Inspect compound words with a dictionary

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use GET or POST with a JSON body on `/_analyze` (admin) or
`/{index}/_analyze` (read access to the named index). The dictionary
exists for one analysis request. It does not configure mappings, write
postings, expand search queries or change keyword and identifier lookups.

```http
POST /_analyze
Content-Type: application/json

{
  "text": "Waterfles snowball",
  "tokenizer": "standard",
  "filter": [
    "lowercase",
    {"type": "dictionary_decompounder", "word_list": ["water", "fles", "snow", "ball"]}
  ]
}
```

Position zero contains `waterfles`, `water`, `fles`, each spanning offsets
0 through 9 (exclusive). Position one contains `snowball`, `snow`, `ball`
at offsets 10 through 18. Offsets and lengths use UTF-16 code units.
Omit `"lowercase"` to preserve case. Matching is exact and the filter
does not lowercase the dictionary itself.

## Matching rules and limits

- Keep the original token (lowercased if requested). At five or more
  UTF-16 units, emit every dictionary match, ordered by start and then
  increasing length. Keep overlapping, repeated and whole-token matches.
  Duplicate dictionary entries have no additional effect. Each match
  inherits its parent token's position, type and full offsets.
- Provide 1–256 alphanumeric entries of 2–15 UTF-16 units each, up to
  8 KiB of combined UTF-8 bytes before deduplication. No files, plugins,
  custom length settings, other filters, `field` or `analyzer` options.
- The HTTP body limit is 64 KiB. Text is a single string of up to
  16 KiB. Runs above 255 UTF-16 units or more than 4,096 output tokens
  including expansions reject the request without a partial token list.
- This analysis chain splits at non-alphanumeric characters using
  Tantivy. It preserves case by default and has its own length limit.
  The [ordinary standard analyzer](analyze.md) lowercases tokens and
  skips runs of 40 or more UTF-8 bytes. Unicode case tables, punctuation,
  emoji and numeric token labels can differ from OpenSearch.

Run `node benchmarks/decompound.mjs RUST_PORT OPENSEARCH_PORT` on
disposable loopback servers. The script only sends analysis requests.
It checks Dutch and English compounds, repeated and overlapping matches,
case, the five-unit threshold and supplementary Unicode characters.
