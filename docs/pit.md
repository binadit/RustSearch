# Stable match-all exports with a point in time

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main, a point in time (PIT) keeps one small physical index stable across cursor requests. Use it when rows may be inserted, updated or deleted during an export. The captured documents and sortable fields survive mapping rebuilds. The ordinary [search_after cursor](search-after.md) still uses the latest reader.

## Request sequence

1. Send `POST /products/_search/point_in_time?keep_alive=30s` without a body. The response includes `pit_id`, `creation_time` in epoch milliseconds and `_shards`.
2. Send the JSON below to `POST /_search` or `GET /_search`. Replace `PIT_ID` with that ID. Do not include an index in the search URL.

```json
{
  "pit": {"id": "PIT_ID"},
  "query": {"match_all": {}},
  "size": 100,
  "sort": [{"price_cents": "asc"}, {"_id": "asc"}]
}
```

3. Reuse the response's `pit_id` and the same sort. For each following page add the last hit's complete sort array, for example `"search_after": [1299, "SKU-7"]`. Stop at an empty page. Preserve exact signed 64-bit numbers. The cursor is exclusive. Ascending uses array minima, descending maxima. A missing value ties with the corresponding signed maximum or minimum, with ascending IDs breaking ties.
4. Send `DELETE /_search/point_in_time` with `{"pit_id":["PIT_ID"]}`. Close accepts one ID per request. A successful response contains `pits[0].successful = true`.

The export uses a single physical index on a standalone server or publisher. A [write group](cluster.md) member holds a point in time by itself: send every page to the member that opened it. A [shard router](shards.md#point-in-time) combines one view per shard. With CLI authentication enabled, all three routes require the same admin credential. The server stores its position in the key list and a random 128-bit PIT ID. Without authentication all local clients share an identity. Treat IDs as private. Never pass an ID in a URL.

## List or close all

On main `GET /_search/point_in_time/_all` lists what is open and `DELETE` on the same path closes it, both without a body. Use it to free the two places per index after a client stopped halfway.

- Both cover only the points in time that the same credential opened. Another administrator sees an empty list. OpenSearch covers those of everyone. Without authentication all local clients share one identity, so a delete also ends the exports of others.
- Every row has `pit_id`, `creation_time` and `keep_alive`, both in milliseconds. A deletion returns `successful` with each ID.
- Scrolls are not listed. The [shard router](shards.md) does not offer these routes.
- These two have run on RustSearch only.

## Limits and failure behavior

- Keep-alive is 1 through 60 whole seconds, written with a lowercase `s`. Lifetime starts at capture and cannot be extended. A closed, expired or unknown ID, an owner mismatch, deletion of the physical index or a server restart yields HTTP 404 on subsequent page requests. Reopening captures a new view. Restart the export from the first page.
- Up to eight sessions per server, two per physical index. Opening and still-running revoked sessions count toward both limits. Capacity, lock contention during open and a capture exceeding its five-second budget return HTTP 429. Expiration is checked on access and while scanning. Idle sessions are swept once a second.
- Each snapshot permits 20,000 live documents, 256 segments, 8 MiB of stored JSON plus ID bytes and 64 KiB of JSON per document. It stores one 16-byte minimum/maximum pair per live document per sortable long field, up to 65,536 pairs (1 MiB), plus bounded row, field-name and allocation overhead. At least one eligible long field is required. These are payload budgets, not process RSS limits.
- Specify one long field then ascending `_id`. Only `match_all` or an omitted query is supported. Omit `from` or set it to zero. Page size is at most 10,000 hits with at most 1 MiB of source and ID bytes. This budget excludes response metadata. Page requests are limited to 16 KiB, close requests to 1 KiB. Unsupported options and over-budget snapshots or pages fail without partial results. Reduce page size if a page exceeds its budget.
- No aggregations, filters, aliases, followers, highlights, search pipelines, multi-search or scroll in this subset. A deleted document remains readable through a previously opened PIT until the session closes or expires.

## Cost and evolution

Opening scans all live rows from one reader, copies stored source bytes, and reduces long columns to their extrema. It releases catalog and mapping locks before the scan. A completed snapshot owns no searcher, writer or old segment files. A page scans and sorts bounded keys in memory and decodes only the requested rows. Workers check for disconnection, revocation and expiry during scans and before returning. Cancellation is cooperative. A storage read, sort or response encoding can finish before the next check.

For larger exports a future implementation could pin immutable segments and a matching schema instead. That requires an accounting system for retained file bytes across merges and rebuilds, a budget for open file handles, and deferred reclamation that survives concurrent index deletion. Increasing the copy limits alone would increase memory use and opening latency.

## Reproduce

Run `node benchmarks/pit.mjs 19264 19263` with Node.js 22.13+ and two disposable local servers. Each probe creates and deletes its own temporary index. It checks 16 pages in both directions across a replacement, deletion and insertion, including ties, arrays, missing values and signed integer extremes. Rust tests additionally cover dynamic mapping rebuilds, the normal cursor baseline, owner isolation, restart, expiry, cancellation and memory limits.
