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

## Match incoming offers against saved filters

Import `percolator` from `tools/search-template.mjs` to match one event
against up to 256 named subscriptions in your application, without
storing or sending the event.

```js
import {percolator} from './tools/search-template.mjs';
const match = percolator({
  index:'offers', size:10,
  fields:{brand:'keyword', stock:'boolean', cents:'lte'}
}, {
  standard:{brand:'Nova', stock:true, cents:1000},
  premium:{brand:'Nova', stock:true, cents:2000}
});
match({brand:'Nova',stock:true,cents:1001}); // ['premium']
```

All subscriptions use the same template. Every field must match.
Keywords are case sensitive, booleans are strict and the incoming
integer must be at most the subscribed limit. Project the event onto
the template fields first. Missing fields yield no matches. Null,
arrays, unknown fields and invalid types throw TypeError. Analyzed text
is unsupported. Use subscription names following the field name rules.
The template index and size are validated for reuse in forward searches.
The local scan returns all matching names in declaration order regardless
of page size. Recompile when subscriptions change and isolate each
tenant's authorized subscriptions in a separate matcher.

This is a client helper. It does not add a percolator mapping or a
percolate endpoint to RustSearch. Run `node benchmarks/percolate.mjs`
offline, or append disposable RustSearch and OpenSearch ports in that
order. The probe checks four equivalent forward searches on each engine
and seven native OpenSearch percolations using temporary indexes.
