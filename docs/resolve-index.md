# Resolve index names (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

`GET /_resolve/index/{names}` tells which indexes, aliases and data streams a list of names stands for. It reads no documents and needs the admin grant.

```sh
curl -s 'http://127.0.0.1:19264/_resolve/index/tickets*,current'
```

```json
{
  "indices": [{"name": "tickets-v2", "aliases": ["current"], "attributes": ["open"]}],
  "aliases": [{"name": "current", "indices": ["tickets-v2"]}],
  "data_streams": []
}
```

- Give 1 to 64 names or patterns with `*`, separated by commas. Results are in name order.
- A name that does not exist is left out. The status stays 200, so check the lists and not the status.
- An alias is listed with its physical indexes. These appear under `indices` only when their own name matches.
- A data stream is listed with its backing indexes. A backing index is hidden: a pattern finds it only when the pattern starts with a dot.

## Differences from OpenSearch

- Exclusions such as `-tickets-old`, options such as `expand_wildcards` and a request body return 400.
- An index that is named twice is listed once. OpenSearch 3.9.0 repeats it.
- Names with characters other than ASCII letters, digits, `_`, `-`, `.` and `*` return 400.

## Evidence

`server/tests/resolve.rs` checks patterns, a group alias, refused requests and grants. `node benchmarks/resolve-index.mjs PORT [SECOND_PORT]` compares 14 lists of names over two indexes, two aliases and a data stream with fixed expectations. It passed on main and on the official OpenSearch 3.9.0 container image.
