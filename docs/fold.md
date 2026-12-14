# Accent folding for full-text search

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `rs_fold_v1` on an explicit text field when a customer typing
`cafe` should also find `Café`. Keep a keyword subfield for exact lookups.

```http
PUT /products
Content-Type: application/json

{
  "mappings": {
    "properties": {
      "name": {
        "type": "text",
        "analyzer": "rs_fold_v1",
        "fields": {"keyword": {"type": "keyword"}}
      }
    }
  }
}
```

```http
PUT /products/_doc/1
Content-Type: application/json

{"name": "Café Straße"}
```

```http
POST /products/_search
Content-Type: application/json

{"query": {"match_phrase": {"name": "cafe strasse"}}}
```

The response retains `Café Straße` in `_source`. A `term` query on
`name.keyword` still requires the original spelling, punctuation and case.
The existing 8,192-byte limit for virtual keywords applies. Longer values
remain in the text field while the virtual keyword is omitted.

## Token behavior

Inspect tokens with `POST /products/_analyze` and
`{"field":"name","text":"Café Straße"}`, or send
`{"analyzer":"rs_fold_v1","text":"Café Straße"}` to `POST /_analyze`.
These examples produce `cafe` and `strasse`. Analysis offsets use UTF-16
positions in the original input. Highlights retain the original spelling.

The fixed Tantivy pipeline splits on non-alphanumeric characters, drops
tokens of 40 or more UTF-8 bytes before lowercasing and then applies
ASCII folding. Its character table covers many Latin accents and some
ligatures. Combining marks can split a word. The profile does not perform
Unicode normalization, translation or stemming. Dynamic mappings and
ordinary text keep their previous behavior.

- Match, phrase, proximity and match-boolean-prefix queries use the
  mapped analyzer. Mixed-field searches apply each profile to its own
  fields and preserve per-token field weights.
- Prefix, wildcard and fuzzy queries compare against indexed terms.
  Use the folded, lowercase spelling in those requests.
- Only explicit `text` mappings may set this analyzer. For language-specific
  word stems choose a [stemming profile](stemming.md) instead. Separate
  search analyzers and arbitrary analysis settings are unsupported.

## Migration and compatibility

To change an existing field, create another index with the desired mapping,
reload documents from their source, verify results and switch the alias.
The local reindex operation preserves the original mapping. Templates and
streams keep the selected profile when reopened.

Upgrade followers and restore tools before enabling the profile. Existing
indexes without folded fields need no migration. Folded indexes have a
schema marker that prevents earlier builds from treating the field as
plain text. The snapshot envelope remains rs2. The schema contains the
new field variant `rs_fold_v1`, which older readers reject. A running
older follower could continue serving stale results. Before rollback,
retain a compatible copy of the original data and check replication status.

Rust callers can use `FieldType::FoldedText` and `Analyzer::FoldV1`.
Exhaustive enum matches may require new arms.

Run `node benchmarks/fold.mjs RUSTSEARCH_PORT [OPENSEARCH_PORT]` on
disposable loopback servers. The comparison defines a custom OpenSearch
pattern tokenizer followed by lowercase and ASCII folding for short,
precomposed examples. Token labels, long terms and Unicode boundaries
can differ across engines. The probe compares token text, offsets,
positions, mappings, hit counts and source preservation, then removes
its own random index.
