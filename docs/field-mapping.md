# Inspect individual field mappings

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `GET /{index}/_mapping/field/{fields}` to check a field type before choosing a query. With authentication enabled, grant `read:catalog` for the example below or use an administrator token.

```http
GET /catalog/_mapping/field/title.keyword,stock,missing
```

For a text field with a keyword subfield and a long stock field, the response is:

```json
{
  "catalog": {
    "mappings": {
      "title.keyword": {"full_name":"title.keyword","mapping":{"keyword":{"type":"keyword"}}},
      "stock": {"full_name":"stock","mapping":{"stock":{"type":"long"}}}
    }
  }
}
```

The outer key is the full path. The inner key is the last segment. Selecting a text field includes its declared subfields. Unknown names, object containers and nested containers are omitted. If nothing matches, an existing index returns HTTP 200 with an empty mappings object.

## Every index (main only)

`GET /_mapping/field/{fields}` answers for all physical indexes at once and needs admin access. An index without any of the fields is listed with empty mappings. The same rules apply to the names. This form has run on RustSearch only.

## Scope

- One physical index, or all without a name. Aliases do not resolve. An unknown physical index returns 404 after authorization. A token without read access returns 403.
- Supply 1 to 64 distinct comma-separated field paths. Each decoded path accepts at most 128 UTF-8 bytes and 16 nonempty dot-separated segments. Segments accept Unicode letters and numbers, hyphens, underscores and `@`, with no leading underscore.
- This subset rejects duplicate selectors, wildcard patterns, metadata fields such as `_id`, query options such as `include_defaults`, and request bodies with HTTP 400. It does not expose index-level metadata.

## Reproduce

Run `node benchmarks/field-mapping.mjs RUST_PORT OS_PORT` with two disposable loopback servers. The script creates and deletes a unique synthetic index on each server and checks eleven responses against the same expectations. Run `cargo test -p rustsearch-server --test field_mapping --test auth` for limits, negative cases and CLI authorization.
