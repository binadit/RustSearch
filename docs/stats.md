# Local document statistics

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `GET /tickets/_stats/docs` to check a single index. With CLI authentication
this requires a read grant for the requested name. A read alias returns its
physical target name and that target's counts. Alias and physical grants are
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

To compare disposable loopback instances without authentication, run
`node benchmarks/stats.mjs 19264 19263`. The probe creates one random index
per server, inserts two documents, deletes one, checks both routes and
removes its own index. It reports the observed deletion count separately
because Lucene and Tantivy retain different internal records.
