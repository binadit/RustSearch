# Inspect local index readers

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `GET /_cat/indices` for all physical readers or
`GET /_cat/indices/orders` for one exact local target. Both endpoints
require admin privileges when CLI authentication is enabled. Send no
request body. With no parameters the response remains a JSON array
containing the four default columns.

A read alias selects all its current physical indexes. A logical stream selects
each of its online backing generations, including sealed generations.
The global table includes each ordinary index and online backing once.
Aliases add no extra rows. Offline generations are excluded. Rows are
sorted by physical index name. An empty catalog returns `[]`.

## Choose columns

Supply `format=json` and a comma-separated `h` list to select columns.
Each key uses the requested spelling. All values are strings.

| Default key | Other spellings | Local meaning |
| --- | --- | --- |
| `index` | `i`, `idx` | Physical index or backing name |
| `docs.count` | `dc`, `docsCount` | Live documents in the committed reader |
| `status` | `s` | `open` |
| `health` | `h` | `green` for the open local reader |

For example, if the alias `orders` points to `orders-000004`,
`GET /_cat/indices/orders?format=json&h=i,dc` can return

```json
[{"i":"orders-000004","dc":"23"}]
```

Local reader health says nothing about write availability, disk integrity
or replication lag. Concurrent writes may be visible at different times
on different readers.

An unknown name returns HTTP 404. Wildcards, comma-separated targets,
direct backing names, duplicate column spellings, unknown columns and
unsupported query parameters return HTTP 400. Selecting multiple
different spellings of the same column is allowed.

Run `node benchmarks/cat-indices.mjs RUSTSEARCH_PORT OPENSEARCH_PORT`
on disposable loopback servers. The comparison uses unique names and
removes its own active resources. RustSearch keeps retired stream data
in the disposable catalog.
