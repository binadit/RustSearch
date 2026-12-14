# Inspect searchable segments

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `GET /_segments` for every live local physical index, including all
live data stream generations. Use `GET /stock/_segments` for one physical
index, exact alias or logical stream. An alias resolves to its current
physical targets and adds no entries to the global inventory.

Both routes require an admin token when CLI authentication is enabled.
Embedded applications enforcing grants must mark scoped requests with
`ScopedGrant`. Send GET without query options or a body. HEAD, wildcards,
comma lists and verbose output are unsupported. The wire and expanded
body limits are each 1 KiB.

## Reading the result

Check `_shards` for the number of local readers. Each physical name appears
under `indices`. For example, an empty reader for `stock` gives

```json
{
  "_shards":{"total":1,"successful":1,"failed":0},
  "indices":{"stock":{"shards":{"0":[{"num_search_segments":0,"segments":{}}]}}}
}
```

Look at `indices.stock.shards["0"][0].segments`. Keys are full Tantivy
segment UUIDs in compact hexadecimal form. The values contain

| Field | Meaning |
| --- | --- |
| `num_docs` | Live documents in this segment |
| `deleted_docs` | Deleted or superseded rows retained in this segment |
| `size_in_bytes` | Logical segment component bytes from Tantivy space usage |
| `search` | Always true because the inventory visits searchable segments only |

Summing live documents gives the reader count. A merge can change the
segment IDs, sizes and retained deletions. The byte count excludes other
files and filesystem overhead. Use filesystem measurements to plan disk
capacity.

The local reader may still pin older segments after a background merge.
This API omits commit status, committed segment totals, routing, Lucene
generation, version, compound format, attributes and memory estimates.
It cannot verify on-disk integrity. See [offline verification](verify-index.md)
for that separate operation.

## Limits and comparison

One worker pins catalog membership and reads one index snapshot at a
time. Concurrent writes can appear between readers. A follower reports
its local snapshot. Up to 32 live readers and 128 searchable segments
per reader are supported. Cancellation is checked between segments.
An unavailable target, excess segments or a metadata error aborts the
request without partial results.

Run `node benchmarks/segments.mjs RUST_PORT OPENSEARCH_PORT` on disposable
loopback servers. The probe checks live counts before and after updates
and deletes, alias resolution and two stream generations. Segment IDs,
layout and byte counts can differ across engines. It removes its own
randomly named fixtures. RustSearch keeps retired stream data offline
in the disposable server directory.
