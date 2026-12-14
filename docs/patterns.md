# Prefix and wildcard search

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `prefix` when you know how an indexed term starts. For example,
`{"query":{"prefix":{"sku":"AB-"}}}` includes both `AB-` and `AB-01`.
Every character is literal, including a question mark or asterisk.
Use `wildcard` to match the entire term against a pattern.
For example, `{"query":{"wildcard":{"sku":"AB-??"}}}` matches `AB-01`
and `AB-xy`. Use the separate [regexp subset](regexp.md) for a digit class.

Both queries compare case-sensitive indexed terms. Text fields hold
analyzed tokens. For complete unmodified identifiers use keyword fields.
The long form with `{"value":"AB-??"}` is also supported. A wildcard
pattern must begin with a literal and allows up to three operators.
A question mark consumes one Unicode scalar value, including a newline.
An asterisk consumes zero or more. Backslash escapes are unsupported.

## Limits on main

A pattern may contain up to 128 UTF-8 bytes. A search allows up to four
pattern clauses including regexp and match_bool_prefix. Each expansion scans
only the leading literal range in a single reader snapshot, with these limits.

- 4,096 terms visited across segments, including nonmatching suffixes.
- 512 KiB of term bytes visited, including the prefix.
- 128 distinct matching terms. Repeated terms across segments consume scan
  budget even if the expansion needs only one copy. Deleted entries can use
  budget until merge, but do not produce hits.

A wildcard without operators uses direct term lookup. Other wildcard
patterns use a fixed-width state machine after the literal prefix. Scans
check for cancellation at segment boundaries and every 64 term visits.
Long wildcard suffixes also check every 256 scalar values. A matching
document contributes one point per standalone pattern even if multiple
values match.

On main, a broad pattern that previously succeeded may return HTTP 400.
No partial expansion, result page or count is returned for that query.
Neither a narrow filter nor a small page bypasses the limits. Supply a
longer literal prefix. In a multi-search inspect each item's status.

## Identifiers

Prefixes, wildcards and regular expressions can match many distinct codes.
An absent approximate marker never proves an exact match. Keep candidates
separate and verify an identifier with a fresh exact query such as
`{"query":{"term":{"ean":"00011"}}}` on a keyword field.
Keep leading zeroes. A failed exact lookup does not fall back to a
[fuzzy query](fuzzy.md), [autocomplete](autocomplete.md) or
[spelling suggestions](suggest.md).

Run `node benchmarks/patterns.mjs RUST_PORT OPENSEARCH_PORT` on disposable
loopback servers. The probe checks expected IDs and counts for 28 cases
and checks both counts after deletion. Rust tests cover cancellation,
exact and over-limit sizes, matching terms across segments, empty filtered
pages and the separation between candidate queries and exact code lookups.
