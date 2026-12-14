# Match one product variant

RustSearch is designed as an alternative to OpenSearch for local full-text search.

A shop sells black shoes in size 42 and white shoes in size 43. Searching for black size 43 should exclude this product. With an ordinary object mapping, the color and size filters can each match a different array element. On main, declare the path as `nested` before indexing and put both conditions inside **one nested query**.

## Try it on an empty local server

Use a fresh disposable index. This example assumes authentication is disabled on loopback.

```sh
base=http://127.0.0.1:19264
curl -fsS -X PUT "$base/styles" -H 'Content-Type: application/json' -d '{
  "mappings":{"properties":{
    "brand":{"type":"keyword"},
    "variants":{"type":"nested","properties":{
      "color":{"type":"keyword"},
      "size":{"type":"long"},
      "available":{"type":"boolean"}
    }}
  }}
}'
curl -fsS -X PUT "$base/styles/_doc/a" -H 'Content-Type: application/json' -d '{
  "brand":"Acme","variants":[
    {"color":"black","size":42,"available":true},
    {"color":"white","size":43,"available":true}
  ]
}'
curl -fsS "$base/styles/_search" -H 'Content-Type: application/json' -d '{
  "query":{"bool":{"filter":[
    {"term":{"brand":"Acme"}},
    {"nested":{"path":"variants","score_mode":"none","query":{"bool":{"filter":[
      {"term":{"variants.color":"black"}},
      {"term":{"variants.size":43}},
      {"term":{"variants.available":true}}
    ]}}}}
  ]}}
}'
```

Expect zero hits. Changing the requested size to 42 returns document `a` with its whole original array. Two matching variants still return the parent once. A direct root term on a nested child matches no parent. Separate nested clauses can match separate objects.

## Pick a representation

| Data | Mapping and behavior |
| --- | --- |
| Product family | Use one parent with nested variants for same-object matching. A match counts the family once before pagination. Use a separate document per SKU when you need variant-level sorting or individual hits. Use [nested counts](nested-aggregation.md) to count matching families’ children. |
| EAN and model identifiers | Use keyword strings. Preserve leading zeroes. A repeated EAN across documents does not enforce uniqueness. Use stable document IDs and create-only requests to reject duplicates. |
| Descriptions and prices | Use text for analyzed descriptions, long for integer minor currency units, double for approximate measurements and boolean for availability. Declare dates explicitly at the root using a calendar date or RFC 3339 timestamp within the nanosecond range. |
| Null and missing values | A missing path, null, empty list or empty object contributes no matching child values. A null element does not consume an object slot. Repeated objects keep their own slots. Partial updates replace an array in full. |
| Existing object mapping | Automatic mapping flattens objects. Create a fresh explicit nested mapping and reload your source documents to change semantics. Verify counts, then switch the [read alias](aliases.md). The local reindex operation preserves the original mapping. |

## Supported scope

- One level of top-level nested paths. Up to 16 child fields in total and 32 non-null objects per path per document. A single object is accepted too. Each child field uses 32 private index fields. Ordinary indexes allocate none of these. Budget memory and disk accordingly.
- Declare children as keyword, long or boolean fields. Keyword children also accept arrays of up to 64 values. Nulls are allowed. Unknown children, dotted shortcuts, deeper objects and other arrays are rejected.
- Use `score_mode: "none"` and full field paths. Supply one term, an integer range, or a `bool.filter` with one to eight such predicates. Use the nested clause as the whole query or inside a parent `bool.filter`. A filter-only match can have score zero.
- No nested sorting, inner hits, scoring modes other than none or automatic nested inference. The published beta.1 does not implement nested mappings.

Run `node benchmarks/nested.mjs --require-nested 19264 19263` against disposable RustSearch and OpenSearch instances. The [comparison](../benchmarks/nested.mjs) checks expected parent IDs, source JSON and scores for 14 nested cases plus three ordinary object controls.
