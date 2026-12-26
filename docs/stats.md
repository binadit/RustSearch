# Local document statistics

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `GET /tickets/_stats/docs` to check a single index. With CLI authentication
this requires a read grant for the requested name. A read alias returns each
physical target name and its counts. Alias and physical grants are
independent. An unknown index returns HTTP 404. Use `GET /_stats/docs` with
admin access to inspect all physical indexes once each. Send no request
body, query options, wildcards or comma-separated names.

Example for a local test instance without authentication:

```sh
curl -sS http://127.0.0.1:19264/tickets/_stats/docs
```

```json
{
  "_shards":{"total":1,"successful":1,"failed":0},
  "_all":{"primaries":{"docs":{"count":2,"deleted":0}},"total":{"docs":{"count":2,"deleted":0}}},
  "indices":{"tickets":{"primaries":{"docs":{"count":2,"deleted":0}},"total":{"docs":{"count":2,"deleted":0}}}}
}
```

Each open local index contributes one logical shard. Primaries and totals
describe that same local reader, including on a follower. No remote replicas,
index UUIDs or cluster-wide snapshot are implied. Each index is sampled once.
An empty catalog returns zero shards, no index entries and empty objects
for both aggregate branches. An empty index returns zero counts.

- `count` is the number of live documents visible in the reader.
- `deleted` counts physically retained deleted rows, including superseded
  versions. It can drop after segment merges. Do not use this number to
  reconstruct deletion history, infer retained version markers or compare
  the completeness of two different engines.

## Sizes and search targets (main only)

These need admin access, take one exact index, alias or data stream or none,
and accept no body.

| Request | Answer |
| --- | --- |
| `GET /_stats`, `GET /{index}/_stats` | The counts above plus `store.size_in_bytes` |
| `GET /_nodes/stats` | `docs` and `store` over all indexes, for the one node `local` |
| `GET /_nodes/_local/stats`, `/_nodes/stats/indices`, `/_nodes/stats/indices/docs` or `store` | The same, or only that part. Combined as `/_nodes/_local/stats/indices/docs` too. Other nodes and metrics return 400 |
| `GET /_cluster/stats` | The same totals with the number of indexes and shards, the status and the version |
| `GET /_cluster/stats/nodes/_local`, `/_cluster/stats/indices/nodes/_local`, `/_cluster/stats/indices/docs/nodes/_local` or `store` | The same, without `nodes`, or only that part |
| `GET` or `POST /_search_shards`, `/{index}/_search_shards` | One started primary shard per physical index, on the node `local` |
| `POST /_cache/clear`, `/{index}/_cache/clear` | The number of indexes in `_shards` |

- `store.size_in_bytes` adds up the logical sizes in the
  [segment inventory](segments.md). It is not disk use. The other sections of
  OpenSearch, such as indexing, search and merge counters, are absent
  because RustSearch does not keep them.
- Both totals describe the server that answers, also in a write group. Sections
  about the process, memory, disks and thread pools are absent, so a monitor
  must not read a missing section as zero.
- `_search_shards` for an unknown name gives three empty sections, as in
  OpenSearch. The other routes return 404.
- There is no cache of queries, requests or field data. Clearing one
  succeeds and changes nothing. The booleans `query`, `request`,
  `fielddata` and `file` are accepted.
- All other options return 400, among them `level`, `routing` and `slice`.

`node benchmarks/inventory.mjs PORT` checks these ten. It passed on
RustSearch and OpenSearch 3.9.0 on 25 December 2026.

To compare disposable loopback instances without authentication, run
`node benchmarks/stats.mjs 19264 19263`. The probe creates one random index
per server, inserts two documents, deletes one, checks both routes and
removes its own index. It reports the observed deletion count separately
because Lucene and Tantivy retain different internal records.
