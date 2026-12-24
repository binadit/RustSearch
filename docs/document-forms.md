# POST with an ID, op_type and upserts (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Three request forms that OpenSearch clients send for single documents
work on the current `main` checkout. All need a write grant on the index.

## POST with an ID

`POST /tickets/_doc/17` stores the document exactly like `PUT` on the
same path. It replaces the whole document, returns 201 for a new ID and
200 for an existing one, and accepts `if_seq_no` with `if_primary_term`.
`POST /tickets/_doc` without an ID still generates one.

## op_type

`PUT` or `POST /tickets/_doc/17?op_type=create` stores the document only
when the ID is absent. An existing ID returns HTTP 409 and stays
unchanged, like `/tickets/_create/17`. `op_type=index` is the default.

- Any other value, a repeated option and `op_type` on `_create`,
  `_update` or DELETE return 400.
- `op_type=create` cannot be combined with `version`, `version_type`,
  `if_seq_no` or `if_primary_term`.

## Upserts on a partial update

`POST /tickets/_update/17` with a `doc` returns 404 when the document is
missing. Two options create it instead and return HTTP 201 with
`"result":"created"`.

```json
{"doc":{"open":false,"owner":{"team":"IT West"}},"doc_as_upsert":true}
```

The `doc` becomes the new document. When the document exists, the same
request merges the `doc` into it and returns 200.

```json
{"doc":{"open":false},"upsert":{"subject":"Printer offline","open":true}}
```

The `upsert` object becomes the new document as it is. The `doc` is not
merged into it. When the document exists, `upsert` is ignored. With both
options the `doc` is stored.

- A deleted ID continues its version when an upsert brings it back.
- A revision guard cannot match a missing document, so a guarded upsert
  on a missing ID returns 409 and creates nothing.
- The request is not idempotent across a create. After a timeout read the
  document before repeating it.
- A `script` never creates a document. A script on a missing document
  returns 404, and `upsert`, `doc_as_upsert` or `scripted_upsert` next to
  a script return 400 on an existing one.
- `doc_as_upsert` must be a JSON boolean and `upsert` an object.
- No `detect_noop`, `retry_on_conflict` or `_source` in the response. A
  merge that changes nothing still writes a new version.

## Update actions in a bulk request

A bulk request on `/{index}/_bulk` or the global `/_bulk` accepts an
`update` action. Its metadata line needs an `_id`. The next line holds
the same `doc`, `doc_as_upsert` and `upsert` as the single request.

```
{"update":{"_id":"17"}}
{"doc":{"open":false},"doc_as_upsert":true}
{"update":{"_id":"18","if_seq_no":41,"if_primary_term":4}}
{"doc":{"owner":{"team":"IT West"}}}
```

- Each item answers under `update` with status 200 and `updated`, 201
  and `created`, 404 `document_missing_exception` when the document is
  missing and nothing creates it, 409 for a stale revision pair or 400
  when the merged document does not fit the mapping. Other items in the
  batch are unaffected. Check `errors` and every item.
- An ID can appear once per batch, also across different actions.
- `if_seq_no` with `if_primary_term` is accepted. `version`,
  `version_type`, `retry_on_conflict`, `script`, `detect_noop` and
  `_source` return 400 for the whole request.
- A request with `pipeline` and an update action returns 400. A
  processor would see the `doc`, not the document it becomes.
- An update never creates an index. A batch with an update action on a
  missing index returns 404, including its other actions.
- Data streams and indexes of a resumable import refuse update actions.
- In a [local write group](cluster.md) the leader merges and every member
  stores the same resulting documents.

## Evidence

`node benchmarks/document-forms.mjs target/debug/rustsearch` starts one
disposable loopback server with fresh tokens and sends 75 requests. It
checks statuses, results, versions and the stored source after each
form, malformed and unauthorized requests that must change nothing, and
that the scripted increment keeps its rules.

`node benchmarks/bulk-update.mjs target/debug/rustsearch` sends 65
requests to its own disposable server. One batch mixes all four actions
and is compared item by item and document by document. It also checks
guarded items, a deleted ID that returns, 22 requests that are refused
whole and change nothing, among them an import index and a data stream, the global route over two indexes, a batch of
400 updates of which half create a document, and the same state after a
kill and reopen. `server/tests/cluster.rs` applies 21 update items on
the leader of three members and compares versions and sources on each.

`node benchmarks/document-reference.mjs RUSTSEARCH_PORT OPENSEARCH_PORT` checks POST with an ID, `op_type` with POST and PUT, both upsert forms and a missing document with fixed expectations. It passed on main and on the official OpenSearch 3.9.0 container image, so the [route inventory](routes.tsv) lists partial evidence for POST with an ID. It compares statuses, results, versions, error types and stored sources, not every response field. OpenSearch skips a write whose partial document changes nothing (`noop`). The probe does not send such an update.
