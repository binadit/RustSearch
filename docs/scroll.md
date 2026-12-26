# Scroll through a frozen index

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use scroll to export a small physical index while other clients continue
writing. The initial request freezes the index and returns the first page.

```http
POST /offers/_search?scroll=30s
Content-Type: application/json

{
  "query": {"match_all": {}},
  "size": 100,
  "sort": [{"price_cents": "asc"}, {"_id": "asc"}]
}
```

Copy the response's `_scroll_id` into the next request. Use the latest ID
after each successful page. Each ID is a private, single-use 32-character
lowercase hex string. Do not put IDs in URLs or logs. For older clients main
also accepts the ID in the path, `/_search/scroll/{scroll_id}`, with an optional
body that holds only `scroll`. Proxies tend to log paths, so prefer the body.

```http
POST /_search/scroll
Content-Type: application/json

{"scroll_id": "CURRENT_ID", "scroll": "30s"}
```

Both requests also accept GET with a JSON body. Use POST when intermediaries
might drop GET bodies. The total stays fixed through inserts, replacements
and document deletes. Stop at an empty `hits.hits` array. Even this page
returns a fresh ID. Clear it explicitly, also when stopping early.

```http
DELETE /_search/scroll
Content-Type: application/json

{"scroll_id": ["CURRENT_ID"]}
```

Clearing one ID returns `{"succeeded":true,"num_freed":1}`. Bulk clear,
`_all`, URL IDs and point-in-time IDs are unsupported.

## Scope and limits

- Standalone server or publisher only. The CLI with authentication requires
  the same admin credential throughout. Scoped grants cannot open, advance
  or clear scrolls. Without authentication, local clients share an identity.
- A [shard router](shards.md#scroll) offers the same requests over all shards,
  with IDs that can be repeated. A member of a write group refuses a scroll.
- One physical index, no aliases, streams, merged readers or followers.
  Omit the query or use `match_all`. Sort by a long field then ascending
  `_id`. Ascending uses array minima and descending uses maxima. Missing
  values tie with the largest signed long ascending or smallest descending.
  Omit `from` or set it to zero. Page size is 1 through 1,000, default 10.
  No filters, pipelines, highlighting, collapse, aggregations or search_after.
- The initial JSON is limited to 16 KiB, continuation and clear bodies to
  1 KiB. Permit identity encoding. Mandatory gzip is rejected before the
  session changes. No other URL parameters are supported.
- Scrolls and [PITs](pit.md) share the same pool of eight sessions per server
  and two per index. Each frozen snapshot permits 20,000 documents, 256
  segments, 8 MiB of source plus ID bytes, 64 KiB of source per row and
  65,536 long extrema pairs. Capture has a five-second budget. Each page
  scans frozen keys and loads at most 1 MiB of source plus ID bytes.
  For an oversized later page, clear the session and reopen with a smaller
  size. Busy workers or an exhausted pool can return HTTP 429.
- The initial lifetime is 1 through 60 seconds with a lowercase `s`.
  An optional `scroll` on continuation resets the idle deadline on success.
  Omitting it leaves the previous deadline unchanged. The absolute limit
  remains 60 seconds from capture. Index deletion, expiry, server restart,
  a consumed ID or another admin's ID results in HTTP 404.
- Request pages sequentially. Concurrent requests using the same ID cannot
  both advance. One may return HTTP 429 or 404. If a response is lost after
  advancement, restart the export from a new snapshot. For explicit retries
  using client-held sort keys, use a [PIT](pit.md).

Run `node benchmarks/scroll.mjs RUST_PORT OPENSEARCH_PORT` on disposable
loopback servers. The probe checks three writes during an export, ties,
array and missing values, GET and POST, the final empty page and clear.
The single-use ID policy and absolute deadline are local safeguards.
