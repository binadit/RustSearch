# Reuse a search with typed parameters

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use the [Node.js helper](../tools/search-template.mjs) on main to bind an
index, page size and field types once. For example, an application can
offer a product search with a stock switch and a price ceiling in cents.

```js
import {searchTemplate} from './tools/search-template.mjs';

const offers = searchTemplate({
  index: 'offers',
  size: 10,
  fields: {title: 'match', brand: 'keyword', stock: 'boolean', cents: 'lte'}
});
const {index, body} = offers({
  title: 'blue shoe', brand: 'Nova', stock: true, cents: 1000
});
```

Send `body` as JSON to `POST /offers/_search` using an authorized client.
The helper performs no network requests. It builds a fresh object for
each call. Quotation marks and template delimiters in a value remain
data. The server still applies the mapped field analyzer.

| Type | Mapping | Required input | Query |
| --- | --- | --- | --- |
| `match` | text | String | Require all analyzed terms with `operator: and` |
| `keyword` | keyword | String | Exact term filter |
| `boolean` | boolean | Boolean | Exact term filter |
| `lte` | long | JavaScript safe integer | Inclusive upper bound |

Every clause must match. Use one to eight distinct top-level fields.
Names start with an ASCII letter followed by up to 63 ASCII letters,
digits or underscores. The index starts with a lowercase ASCII letter
and accepts up to 63 more lowercase letters, digits, underscores or
hyphens. Size must be an integer from 1 to 100. Strings must contain
non-whitespace text and at most 256 well-formed UTF-8 bytes.

Keep the plan under application control. Pass ordinary parsed objects
with exactly the specified parameters. Missing, extra or mistyped
values throw a generic TypeError. Treat parameter data as sensitive.
A template provides no authorization. Use a scoped read token and
verify the field mappings before relying on the results.

This client-side workflow uses ordinary search requests. Stored scripts,
Mustache evaluation and the OpenSearch search template endpoint remain
outside its scope.

Run `node benchmarks/search-template.mjs` with Node.js 22.13+ for
offline validation. Append one or two disposable loopback ports to
also verify seven result sets on each server. The probe creates six
synthetic offers and deletes its own temporary index.
