# Increment a stock counter

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `POST /inventory/_update/0001` with a write grant on the physical index. The document must exist and its `stock` field must hold one signed integer mapped as `long`. This example subtracts two units.

```json
{
  "script": {
    "source": "ctx._source.stock += params.delta",
    "lang": "painless",
    "params": {"delta": -2}
  }
}
```

A successful request returns HTTP 200 with `result: "updated"` and a new document revision. A stock of 10 becomes 8. Other source fields stay unchanged. A zero delta also writes a new revision. Negative results are allowed. Applications that require nonnegative stock should first read the value, check the proposed result and send the conditional request below.

## Avoid double application

An unguarded increment is **not idempotent**. Sending the same request twice subtracts four units. RustSearch serializes updates on the index, so two unguarded writes both take effect.

1. Read `GET /inventory/_doc/0001` and retain `_seq_no` and `_primary_term` from the same response.
2. Send the body above to `POST /inventory/_update/0001?if_seq_no=17&if_primary_term=3`, substituting the actual values.
3. On a timeout, retry with the **same pair**. A stale revision yields HTTP 409. This can mean the first write succeeded or another writer changed the document. Reconcile the business operation before sending any further increment. Fetching fresh tokens and blindly replaying the delta can apply it twice.

## Supported grammar

RustSearch recognizes one statement, `ctx._source.FIELD += params.delta`, and performs checked integer addition in Rust. It never evaluates source code or loads a scripting engine. The optional `lang` string must equal `painless`.

- Replace `FIELD` with one top-level name matching `[A-Za-z][A-Za-z0-9_]{0,63}`. ASCII whitespace is allowed around the statement and the `+=` operator. One optional trailing semicolon is accepted.
- The script update body is limited to 4 KiB after decompression. The decoded source is limited to 256 UTF-8 bytes.
- The only parameter is `delta`, a signed 64-bit JSON integer. Missing fields, nulls, arrays, strings, fractions, other mappings and arithmetic overflow return HTTP 400. The document and version remain unchanged.
- Duplicate keys, extra statements, comments, stored scripts, [upserts](document-forms.md) next to a script, additional options and mixing `doc` with `script` are rejected. The separate `doc` merge form remains available. Bulk scripts are unsupported.
- A missing document without a revision guard returns HTTP 404. Aliases and followers retain their write restrictions.

## Reproduce

Run `node benchmarks/increment.mjs 19264 19263` against disposable local servers. Each run creates and removes a unique test index. The probe checks increments, decrements, a guarded race, a stale retry, unguarded replay, zero and a missing document. The Rust tests separately check the stricter grammar, bounds, overflow and reopening the index.
