# Inspect tokens on main

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use GET or POST with a JSON body. On an authenticated CLI, the global
`/_analyze` route requires admin access. It works before any index exists.
Use `/{index}/_analyze` with a read grant for that index to check a mapped
field. Neither route writes documents. The result can contain the entire
input, so keep responses private.

Example for a disposable local instance without authentication:

```sh
curl -sS -H 'Content-Type: application/json' \
  -d '{"text":"𐐀 Café","analyzer":"standard"}' \
  http://127.0.0.1:19264/_analyze
```

```json
{"tokens":[
  {"token":"𐐨","start_offset":0,"end_offset":2,"type":"<ALPHANUM>","position":0},
  {"token":"café","start_offset":3,"end_offset":7,"type":"<ALPHANUM>","position":1}
]}
```

Positions start at zero. Offsets measure UTF-16 code units in the original
string, with an exclusive end. The first letter above spans two units.
Empty standard input has no tokens. The `keyword` analyzer keeps the entire
input as a single case-sensitive token of type `word`, even for empty input.

## Limits and differences

- Supply one string in `text`. Omitting `analyzer`, setting it to `standard`
  or setting it to `default` selects Tantivy's default tokenizer. Use
  `keyword` for one literal token, [rs_fold_v1](fold.md) for ASCII folding
  or [rs_nl_stem_v1 and rs_en_stem_v1](stemming.md) for language stemming.
- On the scoped route, replace `analyzer` with `field` for a mapped text
  or keyword field. A virtual `.keyword` field skips values over 8192 UTF-8
  bytes, matching its indexing behavior.
- For request-local compound splitting, see [dictionary analysis](decompound.md).
  Its explicit tokenizer and filter chain have separate token length rules.
- Unknown analyzers, other custom tokenizers or filters, plugins, text arrays, `explain`,
  query parameters and global field analysis return HTTP 400. The request
  body limit is 64 KiB before and after gzip decoding (413). Text is limited
  to 16 KiB, explicit keywords to 8192 bytes and output to 4096 tokens (400).
- Tantivy lowercases alphanumeric runs and skips runs of 40 or more UTF-8
  bytes, leaving gaps in positions. Lucene token boundaries, case handling
  and type labels can differ. For example, with `🐱 fox_01 cat's` the local
  standard analyzer returns `fox`, `01`, `cat`, `s`. OpenSearch 3.9.0
  returned `🐱`, `fox_01`, `cat's`. Use the scoped route to verify how
  RustSearch indexes your own examples.

Run `node benchmarks/analyze.mjs 19264 19263` against two disposable
loopback servers without auth. The probe checks shared cases for both GET
and POST, including UTF-16 offsets and invalid global requests. It creates
and removes a randomly named index on each server for the scoped cases.
