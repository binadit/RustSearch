# Show one result per keyword

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `collapse` to show the cheapest matching offer for each product. Map
`product` and `shop` as keyword fields and `cents` as a long.

```http
POST /offers/_search
Content-Type: application/json

{
  "query": {"term": {"shop": "central"}},
  "collapse": {"field": "product"},
  "sort": [{"cents": "asc"}, {"_id": "asc"}],
  "from": 0,
  "size": 20
}
```

The query selects offers first. Each product contributes its first offer
in sort order. The response pages those winners in the same order.
`hits.total.value` counts all matching offers before grouping. There is
no separate group count. A winning hit includes its usual source, a null
`_score`, `sort` such as `[2499, "a"]` and `fields` such as
`{"product":["000042"]}`. Missing and null keywords form one group without
`fields`. An empty string forms a separate group.

## Show more offers from each group

On main, add one named `inner_hits` object to the collapse request.
This returns group members, not nested child objects.

```json
{
  "query": {"term": {"shop": "central"}},
  "sort": [{"cents": "asc"}, {"_id": "asc"}],
  "collapse": {
    "field": "product",
    "inner_hits": {
      "name": "offers",
      "size": 3,
      "sort": [{"cents": "asc"}, {"_id": "asc"}],
      "_source": false
    }
  }
}
```

For each returned winner, read `inner_hits.offers.hits.total.value` for
the exact number of matching offers in that group. The inner list
`inner_hits.offers.hits.hits` includes the winner first. Every member
carries the physical index, ID, null score and sort values. Only documents
passing the outer query compete. The collector uses the same reader and
does not run a separate query per group.

The name must contain non-whitespace text and fit in 64 UTF-8 bytes.
Supply all four options as shown. Inner size is 1 through 10, and outer
size times inner size cannot exceed 1,000. Repeat the exact outer sort.
Inner source retrieval, independent sorting, offsets and multiple named
groups are unsupported. Outer source filtering does not conceal IDs or
sort values. Authorize the underlying index separately.

## Supported scope

- Use a single reader and an exact query. The group field must have a
  keyword mapping and at most one indexed value per matching offer. A
  second value, even a duplicate or outside the requested page, rejects
  the search. Use an explicit keyword mapping for identifiers. Automatic
  text subfields can omit long keywords.
- The first sort field must be a long. Ascending takes the minimum stored
  value, descending takes the maximum. Missing values use the largest
  signed 64-bit integer ascending and the smallest descending. Ties,
  including real values equal to these sentinels, use the mandatory
  ascending document ID. Preserve integer precision in clients.
- Use `field` and optional `inner_hits` inside `collapse`. No score sort,
  aggregations, distinct counts, approximate candidate queries,
  `search_after`, PIT or merged readers. Every request pins a reader.
  A write between pages can change group membership or order.
- `from + size` can be at most 1,000. The collector scans up to 100,000
  live matches and retains a winner per group plus up to nine extra sort keys when requested. Its 32 MiB work
  budget charges 128 units plus ID and keyword bytes per match and
  eight per numeric sort value. This accounting bounds work and retained
  data independently of allocator overhead. Only final winners load
  stored sources, subject to the 16 MiB page source limit. Cancellation
  and limit failures stop the request without partial results.

Run `node benchmarks/collapse.mjs RUST_PORT OPENSEARCH_PORT` against
disposable loopback servers. The probe creates and deletes its own
randomly named index on each server. Both reject multi-valued group
keys. RustSearch returns HTTP 400 where OpenSearch 3.9.0 returned 500.

## Rust client compatibility

The core library adds optional fields to two public structs. Update exhaustive
`Search` literals with `collapse: None, inner_hits: None` and `Hit` literals with
`collapse_key: None, members: None`. Existing HTTP searches can omit the option.
