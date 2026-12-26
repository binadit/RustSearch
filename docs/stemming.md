# Dutch and English word stems

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `rs_nl_stem_v1` for Dutch or `rs_en_stem_v1` for English when you
want words such as `boeken` and `boek` to match. Assign one language per
text field. Keep a keyword subfield when exact wording matters.

```http
PUT /catalog
Content-Type: application/json

{
  "mappings": {
    "properties": {
      "nl": {"type": "text", "analyzer": "rs_nl_stem_v1",
             "fields": {"keyword": {"type": "keyword"}}},
      "en": {"type": "text", "analyzer": "rs_en_stem_v1"}
    }
  }
}
```

```http
PUT /catalog/_doc/1
Content-Type: application/json

{"nl": "Boeken over planten", "en": "Running shoes"}
```

```http
POST /catalog/_search
Content-Type: application/json

{"query": {"match_phrase": {"en": "run shoe"}}}
```

The example finds document 1. A match for `boek` on `nl` also finds it.
The original wording remains in `_source` and highlights. A term lookup
on `nl.keyword` still requires the complete original string. Virtual
keywords over 8,192 UTF-8 bytes are omitted.

## Check the vocabulary first

Inspect the actual terms with `POST /_analyze` and
`{"analyzer":"rs_nl_stem_v1","text":"Boeken planten"}`. Expect `boek`
and `plant`. For an existing index, use `POST /catalog/_analyze` with
`{"field":"en","text":"Running shoes"}`. Expect `run` and `shoe`.

Tantivy splits alphanumeric runs, drops tokens of 40 or more UTF-8 bytes,
lowercases the remainder and applies the selected Snowball stemmer.
Offsets refer to the original text in UTF-16 code units. A stem can be
a fragment. Some related words produce different stems and unrelated
words can share a stem. Check representative queries before migrating.

- Match, phrase, proximity, match-boolean-prefix, suggestions and
  highlighting use the field's analyzer. Suggestions can return stems.
  Mixed-field search analyzes each token once per profile and applies
  each field's weight in the original order.
- Prefix, wildcard and fuzzy queries compare with stored terms. Inspect
  them first. No language detection, stop-word list, separate search
  analyzer, translation or additional ASCII folding is enabled.
- Ordinary text, dynamically inferred fields, [folded text](fold.md)
  and keyword behavior remain unchanged. The stemmers do not generate
  embeddings or affect vector dimensions.

## Compatibility and rollout

Upgrade readers, followers and restore tools before enabling either
profile. Migrate by creating a fresh index with the new mapping and
loading the original documents. Verify the results before switching
clients. The local reindex operation preserves the original mapping.

Each selected language adds a marker to the on-disk schema. The rs2
snapshot envelope stays unchanged. Its schema includes the selected
analyzer version, which older readers reject. A running older follower
may keep serving stale data. Keep a compatible pre-migration copy for
rollback. Check replication status after publishing the new index.

Rust integrations gain `FieldType::DutchText`, `FieldType::EnglishText`,
`Analyzer::DutchV1` and `Analyzer::EnglishV1`. Update exhaustive matches.
Enabling Tantivy's `stemmer` feature adds `rust-stemmers` 1.2.0 to the
core dependency graph. The separate counter crate remains independent.

RustSearch stays on Tantivy 0.26.2 for now. Tantivy 0.27.0 replaces this
stemmer. In a trial on 26 December 2026 with 279,847 words and generated
Dutch forms, 62,051 Dutch and 483 English stems differed. `boom` was stored
as `bom` and would be looked up as `boom`. An upgrade would therefore lose
matches in existing indexes without an error. It first needs the old stemmers
under the current names, or new analyzer versions. A core test fixes a few
stems of version 1. The upgrade would also remove the `cargo audit` warning
RUSTSEC-2026-0253 about `lru`. That fault needs a key whose destructor
panics. Tantivy uses plain numbers as keys there.

Run `node benchmarks/stemming.mjs RUST_PORT [OPENSEARCH_PORT]` on
disposable loopback servers. The probe creates and removes a random
index. It checks both mappings, UTF-16 offsets, positions, twelve
queries and original sources. OpenSearch uses a custom pattern tokenizer,
lowercase and its Snowball filters. The sample covers short words only.
Tokenizers and Snowball revisions can differ across engines.
