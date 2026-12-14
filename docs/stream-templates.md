# Data stream templates

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Reserve a prefix for data streams by adding an empty `data_stream` object to
a composable index template. For example, send this JSON to
`PUT /_index_template/audit-events` on a disposable instance.

```json
{
  "index_patterns": ["audit-events-*"],
  "priority": 20,
  "data_stream": {},
  "template": {
    "mappings": {
      "properties": {
        "@timestamp": {"type": "date"},
        "actor": {"type": "keyword"}
      }
    }
  }
}
```

The highest-priority matching template decides the kind of resource. For
this example, `PUT /audit-events-today` returns HTTP 400. Use
`PUT /_data_stream/audit-events-today` to create the stream. An ordinary
template with higher priority would instead block stream creation. Changing
or removing a template must leave every existing stream covered by a
winning stream template. New mappings apply to future backing indexes.

RustSearch requires an explicit `@timestamp` date in the final mapping.
Component templates can supply the field. Component updates that would
invalidate a stream template fail before persistence. Only the empty
`data_stream` object is accepted and returned. Custom timestamp fields
and other marker options are unsupported.

OpenSearch 3.9.0 also rejects ordinary index creation for this pattern.
It can add a missing date at stream creation and reports the default
timestamp field in the template response. For migration, explicitly map
the date and submit `"data_stream": {}` in place of that expanded marker.

Run `node benchmarks/stream-templates.mjs PORT [SECOND_PORT]` against
disposable loopback servers to compare the explicit mapping, template
readback and regular index rejection. The probe cleans up its own names.
