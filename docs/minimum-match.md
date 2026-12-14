# Minimum matches on main

Use `minimum_should_match` to let a product search match some of the customer's words. Keep mandatory restrictions in `bool.filter`. For example, on a catalog with a text title and a boolean availability field, this request requires an available item with at least four of the five title tokens.

```json
{
  "query": {
    "bool": {
      "filter": {"term": {"available": true}},
      "must": {
        "match": {
          "title": {
            "query": "blue wool winter coat men",
            "minimum_should_match": "-25%"
          }
        }
      }
    }
  }
}
```

The object form of `match` requires exactly `query` and `minimum_should_match` on one text field. The minimum applies after analysis, with at most 64 tokens and 4096 bytes of trimmed input. The original string form of `match` still requires all analyzed words. Use a keyword field with a term query for an exact identifier.

For `bool`, the minimum counts immediate `should` clauses. The existing limit of 32 total Boolean clauses applies. This example requires any two optional clauses.

```json
{
  "query": {
    "bool": {
      "should": [
        {"term": {"brand": "Alpine"}},
        {"match": {"title": "coat"}},
        {"range": {"price": {"lte": 10000}}}
      ],
      "minimum_should_match": 2
    }
  }
}
```

## Rules

| Input | Effect with five clauses |
| --- | --- |
| `2` or `"2"` | Require two. |
| `-2` or `"-2"` | Allow two misses, requiring three. |
| `"75%"` | Round the required count down to three. |
| `"-25%"` | Round allowed misses down to one, requiring four. |
| `"2<-25% 9<-3"` | Require four. Up to two clauses require all, three through nine allow 25% misses, and ten or more allow three misses. |

Use whole numbers with magnitude up to 2147483647. Percentages range from -100% to 100%. A string rule is limited to 128 bytes. Separate conditional rules with spaces, use increasing nonnegative thresholds and omit spaces around `<`. The last threshold strictly below the number of optional clauses selects the rule.

A pure disjunction always requires at least one match. A mandatory `must` or `filter` lets the optional minimum fall to zero. A nonempty Boolean query with a minimum above its number of optional clauses now returns zero hits instead of HTTP 400. A Boolean query containing only a valid minimum matches all documents. Empty clause arrays remain invalid.

An analyzed query without tokens returns zero hits. OpenSearch 3.9.0 treats a single analyzed token as a term query even if the requested minimum is higher. RustSearch follows that behavior. With two or more tokens, a minimum above the token count yields zero hits.

## Verification

Run `node benchmarks/minimum.mjs RUST_PORT REFERENCE_PORT` against two disposable loopback instances. The [probe](../benchmarks/minimum.mjs) creates a uniquely named temporary index on each server and removes it on exit. Its 46 cases check expected document IDs, explicit numeric sort order, total hits and counts. They do not establish equal relevance scores or tokenizer behavior for arbitrary input.

See also the [OpenSearch minimum should match reference](https://docs.opensearch.org/latest/query-dsl/minimum-should-match/).
