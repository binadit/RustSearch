# Autocomplete on main

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `match_bool_prefix` to retrieve candidate documents while a person types.
For example, find black printers by completing the last word of the input.
Send this body to `POST /products/_search` with `title` mapped as text.

```json
{
  "size": 5,
  "query": {
    "match_bool_prefix": {
      "title": {"query": "black prin", "operator": "and"}
    }
  }
}
```

"Black printer" and "Printer black" both qualify. "Black ink" lacks a term
starting with "prin". "Blackbird print" lacks the complete token "black".
A trailing space matters. With "black prin " both terms are complete, so
"printer" no longer satisfies "prin".

The short form `{"match_bool_prefix":{"title":"black prin"}}` uses the default
`or` operator. Any complete token or the final prefix suffices. Use `and` if
every token must contribute. Neither operator requires adjacent words.
Operators are case-insensitive. No other options are supported.

## What to display

This query returns documents, not a list of distinct completion strings.
Search results, multi-search items and successful explain responses containing
autocomplete or fuzzy clauses include `"_rustsearch":{"approximate":true}`.
The marker applies even to optional, negative or filter clauses. The count API
keeps its regular shape. Keep suggestions separate from verified matches.
Verify an identifier with a separate exact term on a keyword field, such as
`{"query":{"term":{"ean":"00011"}}}`.

## Analysis and budgets

- One `match_bool_prefix` clause per search on a single text or keyword field.
  It consumes one of the four pattern slots and one match-field slot. The
  clause works alone or in Boolean must, filter, should and must_not groups.
- Use a nonblank query through 256 UTF-8 bytes and at most 16 analyzed tokens.
  Text uses the field tokenizer and lowercase conversion. Alphanumeric text
  runs of 40 bytes or longer are rejected because the default analyzer would
  discard them. Punctuation alone on text returns no matches.
- Only a token ending at the end of the input becomes a prefix. Trailing text
  separators complete the last token. Keywords keep the full input, including
  case and spaces, as one prefix. A prefix requires at least two Unicode scalar
  values after analysis.
- Expansion visits at most 4,096 terms and 512 KiB of term bytes in the selected
  range, with at most 128 distinct completions. Repeated terms across segments
  and terms pending deletion cleanup consume scan budget. Hits exclude deleted
  documents. Exceeding a limit returns HTTP 400 without partial matches. Ask for
  more input when the prefix is too short or broad.
- Complete terms use normal text relevance. Matching the prefix contributes
  one point regardless of the number of matching completions in a document.
  Boolean filters contribute zero. Scores and tokenizer behavior may differ
  from OpenSearch.

## Reproduce

Run `node benchmarks/autocomplete.mjs 19264 19263` with disposable,
unauthenticated loopback instances. The [probe](../benchmarks/autocomplete.mjs)
creates and deletes a unique index on each server. Both RustSearch and
OpenSearch 3.9.0 passed 22 comparisons of expected IDs in explicit numeric
order, total hits and counts. They include case, accents, trailing separators,
keyword prefixes, Boolean groups and an exact control. The comparison does
not measure relevance order or latency.
