# Switch an alias on one server

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main, an administrator can give clients a stable name while replacing the physical index. This guide covers a single existing local index. Use a [read-only group](multi-alias.md) for 2 to 16 indexes. Aliases are read-only by default. Alias changes are local metadata and do not propagate to snapshot followers.

## Prepare a switch

1. Load a fresh index. Keep the old one until rollback is no longer needed. Check documents, permissions, counts and search results on both.
2. Pause writes or reconcile changes since the copy. A switch does not copy changes made after a snapshot.
3. Inspect the current target with `GET /_alias/current`. HEAD on the same path checks existence. Both operations require admin when authentication is active.

To create the alias, send this JSON to `POST /_aliases` with admin authority.

```json
{"actions":[{"add":{"index":"catalog-v1","alias":"current"}}]}
```

A grant for `read:current` follows the alias across switches. Review grants before reusing a name. The target's own read token does not automatically grant access to the alias. Read hits expose the physical name. Keep using the alias for requests if that is the authorized name.

## Change one binding on main

For a single alias, administrators can use PUT, POST or DELETE on either `/{index}/_alias/{name}` or `/{index}/_aliases/{name}`. Use the exact physical index and alias names. The singular route also supports GET and HEAD.

```http
PUT /catalog-v1/_alias/current
Content-Type: application/json

{"is_write_index":true}
```

PUT and POST add the binding or replace its write flag on the same target. An empty body, `{}` or `{"is_write_index":false}` leaves the binding read-only. Only a JSON boolean is accepted for the flag. DELETE requires an empty body and returns 404 if the binding is absent on that target. A missing physical index also returns 404.

The index, the alias or both can come from the body instead. The path stays authoritative: the body supplies only what the path leaves out, and a name in both places returns 400.

| Route | Body |
| --- | --- |
| `PUT /_alias` | `{"index":"catalog-v1","alias":"current"}` |
| `PUT` or `POST /_alias/{name}` and `/_aliases/{name}` | `{"index":"catalog-v1"}` |
| `PUT /{index}/_alias` and `/{index}/_aliases` | `{"alias":"current"}` |

Each may add `is_write_index`. A probe of these seven forms passed on RustSearch and OpenSearch 3.9.0 on 25 December 2026.

Each request allows at most 1 KiB, both on the wire and after gzip decoding. Query options, Origin headers, patterns, routing, filters and body overrides of either name are rejected. Only the local writer accepts changes. A request to attach a second target fails without changing the existing binding. To switch targets atomically, use one batch as shown below.

## Cut over and roll back

Use one request to remove the expected previous binding and add its replacement. All actions validate before publication.

```json
{"actions":[
  {"remove":{"index":"catalog-v1","alias":"current"}},
  {"add":{"index":"catalog-v2","alias":"current"}}
]}
```

Verify the new target and repeat a known search at `POST /current/_search`. In-flight requests can complete against the previous target. To roll back, first reconcile any new writes. Send the same pair with the two physical names reversed.

A missing or mismatched target fails the batch. After a connection failure or server error check the current target before retrying. The server persists one alias table under the data directory. Invalid entries stop startup. The server refuses to delete a referenced index. Remove the alias first if retiring a target.

## Opt in to writes on main

An administrator can enable writes explicitly through `POST /_aliases`.

```json
{"actions":[{"add":{"index":"catalog-v1","alias":"current","is_write_index":true}}]}
```

Include the flag on each replacement. Setting it to false or omitting it leaves the binding read-only, even for one index. OpenSearch can infer a writable single target when the flag is absent. Existing RustSearch bindings remain read-only. Before downgrading, remove flagged bindings or replace them with unflagged ones so older releases can read the alias file.

Use `PUT /current/_doc/1?require_alias=true` or `POST /current/_bulk?require_alias=true`. The same option works for document creation, automatic IDs and updates. A physical or missing name returns 404 with this option. Without it, an ordinary write to a removed name may create a physical index. GET and DELETE reject this option. Document deletion through a writable alias is supported. In an index-scoped bulk action omit `_index` or use the exact alias. Write responses identify the physical target.

The authenticated CLI requires admin for alias writes, even with write grants for both names. An embedded server supplying its own scoped authorization must attach the `ScopedGrant` request extension for non-admin requests. Imports, global bulk, refresh and reindex still require physical names. Writes through aliases cannot enter a marked import target.

A switch waits for writes already pinned to the previous binding, including a complete scoped bulk. Queued requests and retries may resolve to the new target. Reconcile data before switching. Requiring an alias checks its presence and does not guarantee a particular target.

Compare both named mutation routes, explicit flags and cutover with `node benchmarks/write-alias.mjs RUST_PORT OPENSEARCH_PORT` on disposable local servers. The probe creates and removes randomly named fixtures.

## Inspect bindings

Administrators can list local bindings with GET `/_alias` or `/_aliases`.
GET `/{index}/_alias` restricts the result to a physical target or the current members of an alias. Unbound
indexes have an empty aliases object. GET `/{index}/_alias/{name}` checks
one binding and returns 404 for a different target. HEAD on these index
routes checks the same status without a response body. Use exact names.
Wildcard expansion, comma lists and query options are unsupported.

## Supported single-target scope

- Up to 256 aliases and 256 actions per request. The batch route `POST /_aliases` accepts up to 128 KiB.
- Index and mapping reads, document and source reads, multi-get, search, multi-search, count, score explanation and analysis. A multi-search uses the alias named in its URL. An item cannot switch indexes.
- No patterns, filters, routing, nested aliases or automatic replication of aliases. Reindexing requires physical names.
