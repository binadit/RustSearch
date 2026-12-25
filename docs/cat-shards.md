# List shards and segments as tables (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Every index of a server is one started primary shard without replicas. These admin routes show that in the rows that OpenSearch tools read. Each takes no name or one exact index, alias or data stream. A stream has one row per generation.

| Request | Rows |
| --- | --- |
| `GET /_cat/shards?format=json`, `GET /_cat/shards/{index}?format=json` | One per physical index: `index`, `shard`, `prirep`, `state`, `docs`, `node` |
| `GET /_cat/segments?format=json`, `GET /_cat/segments/{index}?format=json` | One per searchable segment: `index`, `shard`, `prirep`, `segment`, `docs.count`, `docs.deleted`, `size`, `searchable` |

```json
[{"index":"stock","shard":"0","prirep":"p","state":"STARTED","docs":"42","node":"RustSearch"}]
```

- Every value is a string. Select columns with `h`, for example `h=index,docs`. The short names `i`, `s`, `p`, `st`, `d`, `n`, `seg`, `dc`, `dd`, `si` and `is` work too and become the key in the row.
- `size` is the logical size of a segment, as in the [segment inventory](segments.md). `bytes=b` gives plain byte counts. It is not disk use, so there is no `store` column.
- An index without documents can have no segments and then no row in the segment table.
- A table without `format=json`, other options, lists and wildcards return 400. An unknown name returns 404.

## Health as one row

`GET /_cat/health?format=json` gives `epoch`, `timestamp` in UTC, `cluster`, `status`, `node.total`, `node.data`, `shards`, `pri`, `relo`, `init`, `unassign` and `active_shards_percent` for the whole server. `ts=false` leaves out the first two. The columns `discovered_cluster_manager`, `pending_tasks` and `max_task_wait_time` are absent, because there is nothing to report in them.

## Health of one index

`GET /_cluster/health/{index}` counts the readers behind one name and `GET /_cluster/health` those of the whole server. `active_primary_shards` and `active_shards` are equal, and no shard moves or waits. A reader that cannot be used fails the request instead of giving another colour.

`wait_for_status=green` or `yellow` and `timeout` are accepted because the answer is always there at once. Other wait options return 400. The route says nothing about disks, [replication](replication.md) or the majority of a [write group](cluster.md). For a missing index OpenSearch waits until the timeout and answers 408 with status `red`. RustSearch returns 404 at once.

## Evidence

`server/tests/layout.rs` compares the segment table with the segment inventory, checks both tables with names, aliases and selected columns, the health counts and the refusals. `node benchmarks/cat-shards.mjs RUST_PORT [OPENSEARCH_PORT]` checks the same rows after five writes and a deletion. It passed on main and on OpenSearch 3.9.0. The part about `_cat/health` follows a recorded answer and has so far run on main only.
