# Match a bounded pattern on a keyword field

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main, use `regexp` for a known code format. For example, on a catalog
with a keyword field named `sku`, send this JSON to `POST /catalog/_search`
with a read grant.

```json
{"query":{"regexp":{"sku":{"value":"AB-[0-9]+"}}}}
```

The short form `{"query":{"regexp":{"sku":"AB-[0-9]+"}}}` is equivalent.
The pattern matches the complete value, including any leading zeroes.
`AB-007` matches. `ab-007`, `ZAB-007`, `AB-007a` and `AB-` do not.
Any one matching value in an array selects its document once. Use a
`term` query when a specific identifier must be verified.

## Grammar and limits

- Use a mapped keyword field or its virtual keyword subfield. Matching is
  case-sensitive. No analyzer, normalization or stemming is applied.
- Start with at least two literal Unicode scalar values. Literals can be
  alphanumeric characters, ASCII spaces, hyphens, underscores or slashes.
- A dot matches one Unicode scalar value, including a newline. At most one
  `.*` is allowed. It matches zero or more scalar values.
- `[0-9]`, `[a-z]` and `[A-Z]` match one ASCII character in the indicated
  range. Append `+` to one of these classes for one or more occurrences.
  For exactly two digits use `[0-9][0-9]`.
- Other syntax, escapes, flags, case folding, custom rewrites, additional
  options and non-keyword fields return HTTP 400. This subset does not
  implement the complete Lucene grammar.
- A pattern may use at most 128 UTF-8 bytes and 63 atoms plus one accepting
  state. Each literal, dot, dot-star or class with optional plus is one atom.
  At most one regexp clause is allowed in a query. It counts toward the
  existing limit of four pattern clauses.

RustSearch scans the literal prefix on the pinned reader and runs a
64-bit state machine without recursion or backtracking. It visits at most
4,096 terms totaling at most 512 KiB, including duplicates across segments
and terms retained pending merges. It permits at most 128 distinct matching
terms. These are dictionary limits, independent of page size, result count
and other document filters. Exceeding any limit fails the request with
HTTP 400. Narrow the prefix and retry. A standalone matching regexp scores
1.0 once per document. Boolean filters and explicit sorting can affect
the reported score.

Cancellable searches check for cancellation at segment boundaries, during
term visits and every 256 scalar values inside a term. No partial term set
is returned. Individual storage operations may finish before cancellation.

Run `node benchmarks/regexp.mjs 19264 19263` on disposable unauthenticated
loopback servers. The [probe](../benchmarks/regexp.mjs) compares 15 shared
cases against fixed expected document IDs. It creates a randomly named
index and deletes only that index. The Rust tests separately check rejected
syntax, dictionary budgets, cancellation and repeated matches.
