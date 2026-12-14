# Explicit fuzzy candidates on main

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use a fuzzy query to suggest a product after a spelling mistake. Verify identifiers separately with an exact `term` query on a keyword field. Existing exact searches never retry with approximate matching.

Here the customer typed `prniter`. The adjacent swap brings `printer` within one edit while keeping the first two letters fixed.

```json
{
  "query": {
    "fuzzy": {
      "title": {
        "value": "prniter",
        "fuzziness": 1,
        "prefix_length": 2,
        "transpositions": true,
        "max_expansions": 50
      }
    }
  }
}
```

A successful search using a fuzzy clause includes `"_rustsearch":{"approximate":true}` at the response root or on the corresponding multi-search item. This marks the entire candidate query, including when a match has zero edits or a Boolean branch is optional. The count API keeps its normal response shape. Clients should retain the original query when interpreting counts.

For an EAN check, store the code as a keyword string so that leading zeros survive. Use a separate exact request.

```json
{"query":{"term":{"ean":"00011"}}}
```

## Supported subset

- One explicit fuzzy clause per search, on one mapped text or keyword field. Internal IDs, nested children and numeric fields are unavailable. The value is a nonblank string up to 64 Unicode scalar values and 128 UTF-8 bytes.
- The query compares the supplied value directly to indexed terms. Text fields generally contain lowercase tokens. Keyword fields preserve whole values. No additional Unicode normalization or case folding is applied.
- `fuzziness` is a required integer from 0 to 2. Zero uses direct term lookup. String distances, automatic distances, boosts and rewrite options are unsupported.
- `prefix_length` defaults to 0 and cannot exceed the number of characters in the input. The prefix and edit distance must match the same term, including on multivalued fields.
- `transpositions` defaults to true. A single adjacent swap then counts as one edit. The implementation uses bounded optimal string alignment on the suffix. With false it uses ordinary Levenshtein distance.
- `max_expansions` is an integer from 1 to 50 and defaults to 50. Exceeding the number of unique matching terms produces HTTP 400. RustSearch returns no truncated set of candidates.
- Each fuzzy clause visits at most 4,096 terms and 512 KiB of term bytes in the selected prefix range across all segments. Repeated terms in different segments count toward these scan limits. Terms pending merge after deletion can consume budget. The normal live document filter still excludes deleted hits. If a scan exceeds a limit the search fails with HTTP 400. Try a longer prefix.
- A scoring fuzzy clause contributes the best individual term score, three minus its edit distance. A filter contributes zero. The normal Boolean combination and explicit sort rules apply. OpenSearch can use different scores and select different expansions under a small limit.

## Comparison

Run `node benchmarks/fuzzy.mjs RUST_PORT REFERENCE_PORT` on two disposable, unauthenticated loopback instances. The [probe](../benchmarks/fuzzy.mjs) creates a uniquely named temporary index per instance and removes it on exit. Its 19 cases compare expected hit IDs in explicit numeric order, total hits and counts, including transpositions, protected prefixes, Unicode, case differences, short terms and exact lookup. They do not compare relevance scores. Rust tests also cover input validation, scan limits, cancellation, score explanations, and separation of approximate and exact multi-search responses.

See the [OpenSearch fuzzy query reference](https://docs.opensearch.org/latest/query-dsl/term/fuzzy/) for its broader syntax.
