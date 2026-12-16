# Page by field value and ID on main

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `POST /products/_search` with a read grant on an index where
`price_cents` is mapped as `long`. Request a first page in ascending
price order, with an explicit ascending document ID to break ties.

```json
{
  "size": 2,
  "sort": [{"price_cents":"asc"},{"_id":"asc"}],
  "query": {"term":{"available":true}}
}
```

Each hit includes a two-element `sort` array and `_score: null`.
Copy the **last hit's entire sort array** into the next request.
For example, if the last hit was SKU-7 at 1299 cents, send:

```json
{
  "size": 2,
  "sort": [{"price_cents":"asc"},{"_id":"asc"}],
  "query": {"term":{"available":true}},
  "search_after": [1299,"SKU-7"]
}
```

The cursor is exclusive. Other products at the same price with IDs after
SKU-7 still appear. IDs are compared as strings, including case and leading
zeroes. The boundary also works if the cursor document is absent. Stop when
`hits.hits` is empty. The total and aggregations cover the entire matching
set on each request, including documents before the boundary.

## Offset pages with one long key

For ordinary HTTP searches and multi-search items, sorting on a single
`long` field now returns a one-element array such as `"sort":[1299]`
and `"_score":null`. Previously these hits omitted the sort key and
reported zero for the score. Consumers must accept null. Use `from` and
`size` within the 10,000-hit window. Keep the explicit ascending ID for
`search_after`. A single value cannot disambiguate ties.

This changes ordering for multivalued and missing long fields compared
with the former first-value collector. The minimum, maximum and missing
rules below apply. RustSearch breaks ties by ascending ID internally.
Other engines can order ties differently without a second explicit key.
No change is made to other field types or existing embedded `search`
and `search_checked` methods. Embedded callers can opt into
`search_with_long_keys` and receive both the long and the tie-breaking ID.

## Limits

- Cursor mode requires exactly two explicit sort keys: one mapped `long`
  field in either direction followed by `_id` ascending. Keep `from` at
  zero or omit it. The page size is at most 10,000 and page sources are
  limited to 16 MiB. A cursor can pass the usual 10,000-hit offset window.
- Ascending uses the minimum array value. Descending uses the maximum.
  Missing, null and empty values sort as 9223372036854775807 ascending
  and -9223372036854775808 descending. They tie with actual values at
  those limits. The ID orders the ties. Use a JSON reader and writer
  that preserve signed 64-bit integers exactly, including missing keys.
  JavaScript Number alone loses precision at those extremes.
- The server retains no cursor state. Keep the same physical index, query
  and sort. Each page uses a fresh reader. Updates, deletions, additions
  or alias switches between requests can change results or cause skips
  or repeats. For a stable match-all export, use the separate [point-in-time API](pit.md). See also [bounded scroll](scroll.md).
- Each request scans all matches. The collector keeps at most one page
  of segment candidates and one merged page at once. Aggregations have
  their own budgets. Offset requests retain up to `from + size` candidates per segment and across segments.

Run `node benchmarks/search-after.mjs RUST_PORT REFERENCE_PORT` using
Node.js 22.13+ and disposable unauthenticated loopback servers. The fixture
checks eight single-key offset pages plus both cursor directions, duplicates, arrays, real integer extrema, absent
fields, totals, aggregation counts, empty final pages and absent cursor
IDs. It creates and removes its own randomly named index. The core test
also checks cancellation and paging past the 10,000th result.
