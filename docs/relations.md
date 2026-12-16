# Find parents and children

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main, use a physical index with direct keyword fields `relation`,
`parent_id` and the field used in the inner term. For example, put
`{"relation":"parent","state":"live"}` at document ID `p` and
`{"relation":"child","parent_id":"p","state":"new"}` at ID `a`.

Find parents with at least one new child using POST /offers/_search.

```json
{"query":{"has_child":{"type":"child","query":{"term":{"state":"new"}}}}}
```

Find children of live parents with the reverse query.

```json
{"query":{"has_parent":{"parent_type":"parent","query":{"term":{"state":"live"}}}}}
```

These filters also work inside `bool.filter` and with `_count`. Use one
relation clause per query. Source and target share a single live reader.
Multiple children can match one parent. Each target appears once before
sorting and pagination. A missing or deleted parent cannot match.
Reusing its ID attaches remaining children to the replacement. There
is no cascade, write-time constraint, routing requirement or score transfer.

A relation scan rejects missing or unknown roles, multiple roles,
parents with a reference, children without one nonblank reference and
multiple term values on the queried side. Missing terms do not match.
Keep references and query values within 512 UTF-8 bytes. The scan limits
are 100,000 segment slots including deletions, 4 MiB of decoded keyword
data including repeated reads and 4,096 distinct matching link keys.
Limit failures reject the request. Use a separate authorized index per
tenant. An outer filter selects result documents only and cannot restrict
the other side of a relationship.

This subset uses two ordinary keyword fields. Convert OpenSearch join
objects before importing. Other relation names, join mappings, nested
relations, scoring options and child inner hits remain unsupported.
Run `node benchmarks/relations.mjs RUST_PORT OPENSEARCH_PORT` against
two disposable loopback servers. The second uses the native parent-join
module. The probe creates and deletes its own temporary indexes.
