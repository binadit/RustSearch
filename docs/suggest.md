# Single-word spelling suggestions

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use a separate GET or POST request to offer spelling alternatives before
running another search. For example, a store might suggest `coffee` for
a customer who types `cofee`.

```http
POST /products/_search
Content-Type: application/json

{
  "size": 0,
  "suggest": {
    "spelling": {
      "text": "cofee",
      "term": {"field": "label", "size": 5, "suggest_mode": "missing"}
    }
  }
}
```

Read `suggest.spelling[0].options`. An option such as
`{"text":"coffee","score":0.8,"freq":2}` means two live documents
contain that indexed word. Each document counts once even when the word
occurs repeatedly. Deleted and replaced documents do not contribute.
The response sets `_rustsearch.approximate` to true and returns zero hits.
A suggestion provides no evidence of an exact identifier match.

The entry's text is the analyzed token. Offset and length refer to the
original input in UTF-16 code units. An existing live word or an analyzed
word shorter than four Unicode scalar values produces no alternatives.
Candidates retain an exact prefix. The remaining distance counts insertions,
deletions, substitutions and adjacent transpositions using optimal string
alignment. Score is one minus distance divided by the shorter full word
length, with a minimum score of 0.5. Ordering is by score, then document
frequency, both descending, then ascending term text.

## Request limits

- One physical index with read permission. An alias, stream, multi-index
  target, search pipeline, URL option or combined document query is rejected.
- At most 4 KiB of JSON. Omit top-level size or set it to zero. Provide a
  single suggestion name of 1 to 64 ASCII letters, digits, hyphens or
  underscores. Use one alphanumeric word of 1 to 39 UTF-8 bytes.
- The field must be text. The field analyzer applies, including the
  optional [folding profile](fold.md). Maximum analyzed length is 64
  Unicode scalar values. Only `missing` mode is supported.
- Inside `term`, `size` defaults to 5 and accepts 1 through 10.
  `max_edits` defaults to 2 and accepts 1 or 2. `prefix_length` defaults
  to 1 and accepts 1 through 8, up to the analyzed word length.
- Each request uses one reader and checks for cancellation. Expansion
  allows 4,096 term visits across segments, 512 KiB of dictionary keys
  and 128 distinct live candidates. Segments without deletions use exact
  stored document counts. Segments with deletions share a 100,000-posting
  budget across the exact check and all alternatives. Exceeding any budget
  fails the request rather than returning a truncated candidate pool.

Compare eight fixed cases with
`node benchmarks/suggest.mjs PORT [SECOND_PORT]` on disposable loopback
servers. The probe checks scores within floating-point tolerance, live
document counts and empty hits, then removes its own random index. The
bounded search and ranking rules can differ from other engines on larger
dictionaries or text with multiple words.
