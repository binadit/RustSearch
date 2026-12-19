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
- Bulk requests have no `update` action.

## Evidence

`node benchmarks/document-forms.mjs target/debug/rustsearch` starts one
disposable loopback server with fresh tokens and sends 75 requests. It
checks statuses, results, versions and the stored source after each
form, malformed and unauthorized requests that must change nothing, and
that the scripted increment keeps its rules.

Not compared with a running OpenSearch.
