# CAT document counts (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `GET /_cat/count?format=json` for all local readers or
`GET /_cat/count/orders?format=json&h=count` for one exact index, alias or
data stream. Both endpoints require admin authority when authentication is
enabled. Scoped readers can use `GET /orders/_count` for a permitted index.

The response contains one JSON row. Every value is a string. For example,
`[{"epoch":"1704067200","timestamp":"00:00:00","count":"42"}]`.
Use `h` to select comma-separated columns. Each requested spelling becomes
a JSON key. Use `ts=false` to hide both time columns.

| Default key | Other accepted spellings | Meaning |
| --- | --- | --- |
| epoch | t, time | Unix seconds |
| timestamp | ts, hms, hhmmss | UTC time in HH:MM:SS |
| count | dc, docs.count, docsCount | Live documents |

The global count includes each physical index and each generation of
every data stream once. An alias contributes no extra documents. A named [read-only group](multi-alias.md) sums all member counts. A named
stream includes earlier generations even if IDs repeat. A deleted document
is absent and an overwrite counts once. Readers are sampled independently,
so concurrent writes can change the total during a request. Any failed reader
or unavailable stream fails the request.

An unknown target returns 404. Missing or non-JSON format, multiple targets,
wildcards, direct backing names, a request body, filters, duplicate parameters,
unknown or repeated columns and selecting no visible columns return 400.
Use the regular count API for filtered requests.

Run `node benchmarks/cat-count.mjs RUST_PORT OPENSEARCH_PORT` on idle
disposable loopback servers. The probe checks changes against each server's
initial count and rechecks that baseline after cleaning up its own fixtures.
Concurrent indexing can invalidate the comparison. The stream rollover
uses RustSearch's explicit guard headers on RustSearch.
