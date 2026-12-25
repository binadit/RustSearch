# See the indexed terms of a document (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

`GET /{index}/_termvectors/{id}?fields=subject` lists the terms under which a document can be found. Use it when a search does not match a document that you expected. It needs a read grant for the index. `POST` works too, with the same options in the body.

```json
{"_index": "tickets", "_id": "a", "_version": 1, "found": true, "took": 0,
 "term_vectors": {"subject": {
   "field_statistics": {"sum_doc_freq": 6, "doc_count": 3, "sum_ttf": 9},
   "terms": {"red": {"term_freq": 2, "tokens": [
     {"position": 0, "start_offset": 0, "end_offset": 3},
     {"position": 2, "start_offset": 9, "end_offset": 12}]}}}}}
```

`POST /{index}/_termvectors` does the same for a document that is not stored: `{"doc": {"subject": "red car"}, "fields": ["subject"]}`. Nothing is written.

| Option | Default | Adds |
| --- | --- | --- |
| `positions`, `offsets` | true | The place of every occurrence. Offsets count UTF-16 units. |
| `field_statistics` | true | `sum_doc_freq` is the sum of `doc_freq` over all terms of the field, `doc_count` the number of documents with the field and `sum_ttf` the number of words. |
| `term_statistics` | false | `doc_freq` is the number of documents with the term and `ttf` how often it occurs in all of them. |

Give an option in the URL or in the body, not in both. `payloads` is accepted without effect, because none are indexed.

## Several documents

`POST /{index}/_mtermvectors` answers up to 64 documents in one request, in the order of the request.

```json
{"ids": ["a", "b"], "parameters": {"fields": ["subject"], "term_statistics": true}}
```

Use `docs` instead of `ids` to give an item its own options, or a `doc` that is not stored. Options in the URL or in `parameters` are the defaults, and an option in an item replaces only that one.

```json
{"docs": [{"_id": "a", "fields": ["subject"]}, {"doc": {"subject": "red car"}, "fields": ["subject"]}]}
```

`POST /_mtermvectors` needs an `_index` in every item and admin access. An unknown index gives an `error` in its own item. The route of one index refuses an item that names another one. A wrong item refuses the whole request with 400, before a document is read.

## Limits

- `fields` is required: 1 to 16 full names of text or keyword fields. Other names are left out of the answer. Patterns return 400.
- A missing document returns HTTP 200 with `found` false.
- For a list of texts the terms have a frequency but no `tokens`, because the values share no text that an offset could refer to. OpenSearch counts on over the values.
- An emoji is a term in OpenSearch and not in RustSearch. Words behind it then have another `position`, with the same offsets.
- With `ids` RustSearch keeps the order of the request and answers an ID that is given twice two times. OpenSearch uses an order of its own and answers it once. Read `_id` in every row, or use `docs`.
- Each text is at most 16 KiB and 4096 words. Longer ones return 400.
- Statistics cover all segments and count deleted documents until a merge, as in OpenSearch. After a merge that removed documents `sum_ttf` can be an estimate.
- `field_statistics` reads the whole term dictionary of the field. Turn it off for repeated requests on a large index.
- `filter`, `per_field_analyzer`, `routing`, `preference`, several indexes and unknown fields in a supplied document return 400.
- Filter and view grants cannot use this route, because the statistics count documents that they hide.

## Evidence

`core/tests/term_vectors.rs` checks terms, places and statistics over several segments, a list, a stemmed field and cancellation. `server/tests/term_vectors.rs` checks both forms, an alias, the options and the refused requests, and that several documents get the answers of single requests. `node benchmarks/term-vectors.mjs RUST_PORT [OPENSEARCH_PORT]` compares 16 answers with counts that it makes itself from the texts. It passed on main and on OpenSearch 3.9.0 on 25 December 2026.
