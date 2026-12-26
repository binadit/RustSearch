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

## The server itself

Clients and management tools ask for these before they do anything else. All need admin access and `format=json` for the `_cat` routes.

| Request | Answer |
| --- | --- |
| `GET /_cat/nodes` | One row: `node.role`, `node.roles`, `cluster_manager`, `name`, `version` |
| `GET /_cat/cluster_manager`, `GET /_cat/master` | One row: `id`, `node` |
| `GET /_cat/plugins`, `GET /_cat/pending_tasks` | `[]` |
| `GET /_cluster/pending_tasks` | `{"tasks":[]}` |
| `GET /_cluster/settings` | `{"persistent":{},"transient":{}}` |

They describe the server that answers. In a [write group](cluster.md) that is not the leader or the whole group: read `GET /_rustsearch/replication` instead. There are no columns for an address, memory, processor use or load, and asking for one returns 400. The last three lines are empty because RustSearch loads no plugins, queues no cluster tasks and has no settings that change for the whole server at run time. `PUT /_cluster/settings` is not supported. [Admission](admission.md) reports requests that wait. The probe of these seven passed on RustSearch and OpenSearch 3.9.0 on 25 December 2026.

## Health of one index

`GET /_cluster/health/{index}` counts the readers behind one name and `GET /_cluster/health` those of the whole server. `active_primary_shards` and `active_shards` are equal, and no shard moves or waits. A reader that cannot be used fails the request instead of giving another colour.

`wait_for_status=green` or `yellow` and `timeout` are accepted because the answer is always there at once. Other wait options return 400. The route says nothing about disks, [replication](replication.md) or the majority of a [write group](cluster.md). For a missing index OpenSearch waits until the timeout and answers 408 with status `red`. RustSearch returns 404 at once.

## Recovery and lost shards

After 0.2.0-beta.3 main also answers what tools ask while they wait for a server:

| Request | Answer |
| --- | --- |
| `GET /_recovery`, `GET /{index}/_recovery` | Per index one shard with `stage` `DONE` and its node. `active_only=true` gives `{}` |
| `GET /_cat/recovery?format=json`, `GET /_cat/recovery/{index}?format=json` | The rows `index`, `shard`, `stage` and `target_node` |
| `GET /_shard_stores`, `GET /{index}/_shard_stores` | `{"indices":{}}`: only shards without a usable copy belong here |

An index is listed only after it has been opened, and one that cannot be opened stops the server from starting. So these answers never show work in progress. How an index was recovered, how long that took and how much was read are not recorded and therefore absent. Read [replication](replication.md) for the progress of a follower.

## One node without replicas

After 0.2.0-beta.3 main also answers these. All need admin access and `format=json` for the `_cat` routes.

| Request | Answer |
| --- | --- |
| `GET /_cat/allocation`, `GET /_cat/allocation/{node_id}` | One row: `shards`, `node`. Disk columns are absent |
| `GET /_cat/segment_replication`, `GET /_cat/segment_replication/{index}` | `[]`: no index has replica shards. [Replication](replication.md) reports followers and write groups |
| `GET /_cat/fielddata`, `GET /_cat/fielddata/{fields}` | `[]`: sorting and grouping read columns on disk |
| `GET /_cat/nodeattrs` | `[]`: attributes cannot be set |
| `GET /_remote/info` | `{}`: [other clusters](shards.md#search-other-clusters) belong to a router |

A node is named `_local`, `local`, `_all` or `RustSearch`. Another name returns 400.

## Evidence

`server/tests/layout.rs` compares the segment table with the segment inventory, checks both tables with names, aliases and selected columns, the health counts and the refusals. `node benchmarks/cat-shards.mjs RUST_PORT [OPENSEARCH_PORT]` checks the same rows after five writes and a deletion. It passed on main and on OpenSearch 3.9.0.
