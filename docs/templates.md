# Apply mappings to new indexes

The `main` branch supports a subset of composable index templates. A template selects a mapping when RustSearch creates an index. This is useful for regular imports where identifiers must keep their leading zeroes, quantities must be integers and searches must use predictable field types. The published `0.2.0-beta.1` binary lacks these routes.

## Daily inventory example

Use a fresh disposable local server and a name prefix reserved for this example. If the CLI uses an auth file, an admin grant is required to manage or inspect templates. The shell examples assume a private test server without authentication.

```sh
base=http://127.0.0.1:19264
curl -fsS -X PUT "$base/_index_template/daily-inventory" \
  -H 'Content-Type: application/json' -d '{
    "index_patterns": ["inventory-*", "opening-stock"],
    "priority": 50,
    "template": {"mappings": {"properties": {
      "sku": {"type": "keyword"},
      "quantity": {"type": "long"},
      "available": {"type": "boolean"}
    }}}
  }'

curl -fsS "$base/_index_template/daily-inventory"
curl -fsS -X PUT "$base/inventory-day1/_doc/a" \
  -H 'Content-Type: application/json' -d '{"sku":"0042","quantity":6}'
curl -fsS "$base/inventory-day1/_mapping"
curl -fsS "$base/inventory-day1/_search" \
  -H 'Content-Type: application/json' -d '{"query":{"term":{"sku":"0042"}}}'
```

Check that the mapping includes `available` even though the document omitted it, and that the exact query finds document `a`. To create the matching index `opening-stock` before the first write, send `PUT /opening-stock` with an empty body or `{}`.

## Resolution and scope

- Use an array of 1 to 16 distinct index name patterns per template. Each pattern is an exact name or a literal prefix with one trailing `*`. A standalone `*` applies to every new index. Prefer a narrow prefix to avoid changing unrelated imports.
- The highest matching priority wins. Priority defaults to 0 and accepts integers through 9223372036854775807. Two overlapping templates cannot share a priority. The winning template supplies the whole base mapping. Lower priority templates contribute no fields.
- A matching template applies to the first document write, first bulk import and explicit index creation. An explicit mapping may add fields to the selected mapping. Conflicting types fail validation. The combined mapping must pass normal index schema checks.
- Template-created indexes use a strict schema. Include every field needed by later writes. An index created without a matching template still supports ordinary mapping inference on its first document or bulk write. Reindex and restore use their own schemas.
- Only `template.mappings.properties` is supported inside `template`. Settings, aliases inside templates, data streams and arbitrary pattern expressions are outside this subset. RustSearch stores up to 64 index templates and 64 component templates. Each catalog is limited to 8 MiB of normalized metadata.

## Manage a template

| Request | Effect |
| --- | --- |
| `PUT` or `POST /_index_template/{name}` | Create or replace the named definition. Supply the entire template. |
| `GET /_index_template/{name}` | Read a named definition in the `index_templates` array. |
| `HEAD /_index_template/{name}` | Check existence without retrieving the definition. An absent name returns HTTP 404. |
| `GET /_index_template` | Read all definitions sorted by name. Treat the response as administrative data. |
| `DELETE /_index_template/{name}` | Remove the definition for future index creation. |

Changes and deletion leave existing index mappings and documents intact. Before replacing a template, save its current definition. To roll back, submit that definition again and verify it on a fresh matching index. For an index created with the wrong mapping, create a corrected destination and copy the data separately.

## Compare with OpenSearch

The [template probe](../benchmarks/templates.mjs) uses Node.js and already running, disposable loopback servers without authentication. It writes templates and indexes under a random prefix and cleans up its own names. It checks inventory membership without printing existing definitions.

```sh
node benchmarks/templates.mjs 19264
node benchmarks/templates.mjs 19264 19263
```

The reference run uses OpenSearch 3.9.0. The comparison covers PUT and POST, lookup and deletion, an equal-priority conflict, a higher-priority exact match, an ordinary prefix match, first document and bulk writes, both empty index creation forms, an explicit additional field and retention of earlier mappings after template replacement and deletion. It does not assert that OpenSearch enforces RustSearch's strict schema rules.

## Reuse a component mapping on main

A component supplies fields to one or more index templates. Create it first.
This example gives each new warehouse index a keyword SKU and an integer bin.

```sh
base=http://127.0.0.1:19264
curl -fsS -X PUT "$base/_component_template/shared-sku" \
  -H 'Content-Type: application/json' -d '{
    "template":{"mappings":{"properties":{"sku":{"type":"keyword"}}}}
  }'
curl -fsS -X PUT "$base/_index_template/warehouse" \
  -H 'Content-Type: application/json' -d '{
    "index_patterns":["warehouse-*"],
    "composed_of":["shared-sku"],
    "template":{"mappings":{"properties":{"bin":{"type":"long"}}}}
  }'
curl -fsS -X PUT "$base/warehouse-one"
curl -fsS "$base/warehouse-one/_mapping"
```

- Admins can use GET `/_component_template` to list components, or GET,
  HEAD, PUT, POST and DELETE on `/_component_template/{name}`. A write
  replaces the named definition. Each component must supply one valid explicit
  mapping. Components cannot reference other components.
- Set `composed_of` on an index template to an ordered array of 1 to 16 exact
  component names. A template with references can omit its own `template`.
  Otherwise keep the original standalone format and omit `composed_of`.
  GET returns the stored references and local mapping. Read the mapping of a
  newly created matching index to check the resolved types.
- The highest-priority matching index template wins as before. RustSearch
  merges its components by mapped field path in list order. Later entries win
  for the same scalar field. The local index template mapping comes last.
  All mapped paths must form a valid schema of at most 256 fields, including
  multi-fields. Conflicting scalar and object paths are rejected. This
  subset does not emulate arbitrary OpenSearch mapping option merges.
- Replacing a component validates every dependent template before publication.
  Missing references and deletion of a component still in use return HTTP 400.
  Remove the references first. Existing indexes keep their original types.
- Definitions are local to the writer. Back up `.templates.json` and
  `.component-templates.json` together while edits are paused. Startup checks
  both catalogs before accepting requests. Standalone definitions from earlier
  builds remain readable. Remove references before downgrading to a build
  without component support.

Run `node benchmarks/components.mjs 19264 19263` on disposable loopback
instances. The [component probe](../benchmarks/components.mjs) compares
named administration, missing and in-use errors, override order, single and
bulk creation, component replacement and retention of earlier mappings.
