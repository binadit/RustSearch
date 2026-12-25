# Field capabilities (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

`GET` or `POST /{index}/_field_caps?fields=...` reports for the mapped fields of an index whether they can be searched and aggregated, in the OpenSearch shape:

```sh
curl -sS 'http://127.0.0.1:19264/tickets/_field_caps?fields=open,owner.*'
```

```json
{"indices":["tickets"],"fields":{"open":{"boolean":{"type":"boolean","searchable":true,"aggregatable":true}}}}
```

- `fields` holds up to 64 comma-separated names or patterns. `*` stands for any run of characters, so `*` selects every field.
- Patterns select leaf fields. Every object or nested field above a selected leaf is listed too, as `object` or `nested` with `searchable` and `aggregatable` false. A pattern that names only an object selects nothing. A text field above a selected subfield such as `subject.keyword` is not added.
- keyword, long, double, boolean and date fields are searchable and aggregatable. Text fields, including the `rs_*` analyzers, report `text` and are not aggregatable. Vector fields report `knn_vector`.
- An alias or data stream reports the physical indexes behind it. Needs a read grant for the name. Unknown names return 404.

## Several indexes

`/_field_caps` covers every index and `/one,two/_field_caps` up to 16 names. Both need the admin grant. A field that has the same type everywhere looks as above. A field whose type differs lists the indexes per type:

```json
{"indices":["one","two"],"fields":{"n":{
  "double":{"type":"double","searchable":true,"aggregatable":true,"indices":["two"]},
  "long":{"type":"long","searchable":true,"aggregatable":true,"indices":["one"]}}}}
```

A field that is missing in some of the indexes is not marked. Read the capabilities of one index to be certain that it has the field.

## Limits

- Metadata fields such as `_id`, `_index` or `_source` are not reported. OpenSearch lists them for matching patterns.
- Wildcards in index names return 400.
- Other options such as `include_unmapped` or `ignore_unavailable`, and any body such as `index_filter`, return 400.

## Evidence

`server/tests/field_caps.rs` checks every field type, parents, patterns, duplicates, several indexes and the refusals. `server/tests/auth.rs` checks the grant. `node benchmarks/field-caps.mjs RUSTSEARCH_PORT OPENSEARCH_PORT` compares `*`, 10 other selections, an empty and a missing index, and adding a field through `_mappings` with fixed expectations, ignoring OpenSearch metadata fields. That part passed on main and on the official OpenSearch 3.9.0 container image. The part over several indexes follows a recorded answer of OpenSearch 3.9.0 and has so far run on main only. A deliberate defect that left out parent objects made it fail.
