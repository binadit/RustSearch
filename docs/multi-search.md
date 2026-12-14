# Sorted pages across physical indexes

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use GET or POST with a JSON body to list documents from 2 to 16 ordinary
local indexes. Supply distinct names separated by commas. With authentication
enabled, this operation requires an administrator token, even if a reader
can access each index separately.

```http
POST /orders-jan,orders-feb/_search
Content-Type: application/json

{
  "query": {"match_all": {}},
  "sort": [{"price": "asc"}, {"_id": "asc"}, {"_index": "asc"}],
  "from": 0,
  "size": 20
}
```

All targets must map the first sort field as `long`. Use `asc` or `desc`.
Array values use the minimum for ascending order and the maximum for
descending order. Missing values share a key with the largest signed
64-bit integer ascending or the smallest descending.

The server orders ties by ascending document ID and then ascending index
name. Those rules apply even when the request omits the last one or two
sort entries. A single sort object such as `{"price":"desc"}` is also valid.
Each hit returns only the requested sort keys, the original source, its
physical index and ID, and a null score. For comparison with OpenSearch,
request all three keys explicitly. Omitting tie-breakers can produce a
different order there.

Omit the query for `match_all`, or supply one exact `term` on a field
mapped as `keyword` in every target. For example, to page through
orders for a particular SKU while preserving its leading zeroes, use

```json
{"query":{"term":{"sku":"000042"}},"sort":[{"price":"asc"},{"_id":"asc"},{"_index":"asc"}]}
```

The value must be one nonblank string of at most 8,192 UTF-8 bytes.
Case, whitespace and accents are significant. A document with several
matching values contributes one hit. Missing document values do not
match. A missing mapping, incompatible type, nested child field,
`_id`, array in the query, object-form term or Boolean combination
rejects the request. The server resolves field IDs per target and
filters each reader before merging the sorted page.

The page starts at
`from` (default 0), with `size` hits (default 10). Their sum must be at most
1,000. The response includes the exact total before pagination, including
for size zero. Identical IDs in different indexes count separately.

The catalog and mappings are checked before scanning. The worker keeps
bounded heaps of sort keys and document addresses. Only hits on the final
page consume the shared 16 MiB stored-source budget. A budget violation
or target failure aborts the whole operation. Readers stay pinned through
fetch, but each index has its own commit boundary. Concurrent writes can
produce different views across indexes or change later pages.

In a comma list, missing physical names, aliases and streams return HTTP 404.
Use a [read-only group](multi-alias.md) as the sole URL target for scoped access. Wildcards,
duplicate names, other queries, score sorting, URL options, aggregations,
pipelines and `search_after` are unsupported. For independent queries, see
`_msearch`.

Run `node benchmarks/multi-search.mjs PORT [SECOND_PORT]` against
disposable loopback servers with one primary shard per index. The probe
checks ascending and descending pages, tied IDs, missing and multivalued
fields and exact totals, then removes its two randomly named indexes.
