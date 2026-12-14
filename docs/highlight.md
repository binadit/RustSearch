# Highlight whole text values

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main, send this JSON to `GET` or `POST /books/_search`. Map `title` as `text` before indexing.

```json
{
  "query": {"match": {"title": "café"}},
  "highlight": {
    "encoder": "html",
    "number_of_fragments": 0,
    "fields": {"title": {}}
  }
}
```

A matching hit includes the following fields.

```json
{
  "_source": {"title": "🚤 Café & BLUE <boat>!"},
  "highlight": {"title": ["🚤 <em>Café</em> &amp; BLUE &lt;boat&gt;!"]}
}
```

The highlighter uses the field tokenizer and offsets into the original value. A match for `blue` marks `BLUE` but leaves `blueberry` intact. Only matching string values appear, in source order. A dotted field such as `item.name` remains a single key in the highlight object. Arrays of objects use ordinary flattened field semantics.

The only inserted tags are `<em>` and `</em>`. The encoder escapes ampersands, angle brackets, both quote characters and forward slashes from the original text. Use highlights for display in HTML text content only. Keep the escaping intact. For quotations or exports use the original `_source`, which may contain untrusted markup.

## Scope and limits

- Use one string-valued `match` on the same explicit text field as the highlight. Both `encoder: "html"` and `number_of_fragments: 0` are required. The field settings must be empty. Custom tags, snippets, other query types, `_count` and `_msearch` highlighting are unsupported.
- Highlighting runs after selection and ranking. It leaves the query's matching rules, hit order, scores and source unchanged. A markup match does not establish that the words form a phrase.
- Each returned page allows up to 4,096 non-null field values and 2 MiB of UTF-8 field text. Limits include array values without a match. Each value may contain up to 16 KiB and 4,096 analyzed tokens.
- Highlight JSON adds at most 1 MiB per page, including escaped characters, tags and field names. Exceeding a limit returns HTTP 400. Request fewer hits or select a smaller field.

## Reproduce

Run `node benchmarks/highlight.mjs 19264 19263` against two disposable local servers. Each run creates and removes a random index. Five cases compare the exact marked strings to fixed expectations, including emoji, accented letters, embedded HTML, punctuation, arrays and dotted names. The multi-term fixture uses documents containing both terms to isolate rendering from differences in query defaults. The probe compares the original source, hit order and score against an unhighlighted search on each server.
