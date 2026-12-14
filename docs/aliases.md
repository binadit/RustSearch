# Switch a read alias on one server

On main, an administrator can give clients a stable name while replacing the physical index. Each alias points to one existing local index. Use separate physical names for writes. Alias changes are local metadata and do not propagate to snapshot followers.

## Prepare a switch

1. Load a fresh index. Keep the old one until rollback is no longer needed. Check documents, permissions, counts and search results on both.
2. Pause writes or reconcile changes since the copy. A switch does not copy changes made after a snapshot.
3. Inspect the current target with `GET /_alias/current`. HEAD on the same path checks existence. Both operations require admin when authentication is active.

To create the alias, send this JSON to `POST /_aliases` with admin authority.

```json
{"actions":[{"add":{"index":"catalog-v1","alias":"current"}}]}
```

A grant for `read:current` follows the alias across switches. Review grants before reusing a name. The target's own read token does not automatically grant access to the alias. Read hits expose the physical name. Keep using the alias for requests if that is the authorized name.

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

## Supported scope

- Up to 256 aliases and 256 actions per request. Request limit 128 KiB.
- Index and mapping reads, document and source reads, multi-get, search, multi-search, count, score explanation and analysis. A multi-search uses the alias named in its URL. An item cannot switch indexes.
- No alias writes, multiple targets, patterns, filters, routing, nested aliases or automatic replication of aliases. Reindexing requires physical names.
