# Preview single-token synonyms on main

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `POST /{index}/_analyze` with index read permission to preview explicit replacements. The global `POST /_analyze` route requires admin access when authentication is enabled. Both routes also accept GET with a JSON body.

```json
{
  "text": "PC computer",
  "tokenizer": "standard",
  "filter": [
    "lowercase",
    {"type": "synonym", "synonyms": ["pc => computer", "computer => device"]}
  ]
}
```

This returns `computer` at position 0 with offsets 0 to 2 and `device` at position 1 with offsets 3 to 11. Both tokens have type `SYNONYM`. Offsets count UTF-16 units in the input, with the end excluded. Each input token is looked up once. Rules apply only to this request. They leave mappings, indexing and search behavior unchanged.

## Limits

- Use `standard` with exactly one inline `synonym` filter, optionally preceded by `lowercase`. Without it, uppercase input terms pass through unchanged.
- Supply 1 to 128 rules with unique source words. Each side contains 1 to 32 ASCII lowercase letters or digits. Allow zero or one ASCII space on either side of `=>`. Multiple source words may map to the same target in separate rules.
- The request limit is 64 KiB. Supply one text string of at most 16 KiB, with up to 4096 tokens of at most 255 UTF-16 units each.
- Unsupported options, duplicate source words, equivalent lists, phrases and file references are rejected. There is no synonym graph or persistent synonym set. The local tokenizer can differ from Lucene around punctuation and Unicode boundaries.

Run `node benchmarks/synonym.mjs RUSTSEARCH_PORT OPENSEARCH_PORT` on disposable local servers without authentication to check the shared examples, including case sensitivity, repeated words, cycles and UTF-16 offsets.

## Find a computer when a customer searches for a PC

Use a scoped read key on a catalog with a standard text field `title`
and a boolean `active` field. Send the example above to
`POST /products/_analyze` with `text` set to `black PC` and just one rule,
`pc => computer`. Read the returned tokens in order. With these plain
words, joining them with a space gives `black computer`. Submit that
string as the query value in `POST /products/_search`.

```json
{"query":{"bool":{
  "must":{"match":{"title":{"query":"black computer","operator":"and"}}},
  "filter":{"term":{"active":true}}
}}}
```

Keep rules and mandatory filters under application control. Skip empty
token lists. Apply the usual match input limits of 64 tokens and 4096
UTF-8 bytes. The field analyzer processes the new query again. Use this
workflow for plain words in canonical catalog titles. It replaces the
original word, so a title containing only PC will no longer match that
word. Keep exact identifiers and SKU lookups outside this workflow.

Run `node benchmarks/synonym-search.mjs RUSTSEARCH_PORT OPENSEARCH_PORT`
on disposable servers to compare four filtered searches with a native
OpenSearch search analyzer and verify unchanged plain search and SKU
lookup. RustSearch does not install a named analyzer in this example.
