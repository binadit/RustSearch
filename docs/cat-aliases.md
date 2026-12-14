# CAT aliases (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `GET /_cat/aliases?format=json` to list the local alias bindings in
alias-name order. Use `GET /_cat/aliases/current?format=json&h=alias,index,w`
for one exact alias and selected columns. Both routes require admin authority
when authentication is enabled.

A missing alias returns HTTP 200 with `[]`. To distinguish missing aliases by
HTTP status, use `HEAD /_alias/current`. The table reads one local alias
snapshot. A later request can see an [alias switch](aliases.md).

Example for a read-only alias created without a write setting.

```json
[{"alias":"current","index":"catalog-v1","w":"-"}]
```

All values are strings. The optional comma-separated `h` parameter keeps
the requested spelling as the JSON key.

| Default column | Other spellings | Value |
| --- | --- | --- |
| alias | a | Logical alias name |
| index | i, idx | Physical target name |
| filter | f, fi | `-` |
| routing.index | ri, routingIndex | `-` |
| routing.search | rs, routingSearch | `-` |
| is_write_index | w, isWriteIndex | Explicit `true`, explicit `false` or `-` for unset |

A [read-only group](multi-alias.md) has one row per target in index-name order. Only explicit `true`
enables admin writes through that alias. Filters and routing are unsupported.
Missing or non-JSON format, extra or repeated parameters, unknown or repeated
column spellings, request bodies, wildcards and lists of names return 400.

Run `node benchmarks/cat-aliases.mjs RUST_PORT OPENSEARCH_PORT` on disposable
loopback servers. The probe checks three temporary aliases, all column
spellings, both routes and removal. It compares only the fixture's rows.
