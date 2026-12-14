# Explicit single-target rollover on main

**The alias stops returning old documents after a switch.** RustSearch keeps the old physical index intact. OpenSearch 3.9.0 retains both read targets when rolling an explicit write alias. RustSearch has one read and write target. Use this operation only when that narrower read set is intended. Use the physical name for historical reads and review the associated grants.

## Preview

An administrator on the writer can request a new, exact physical name for an [explicit write alias](aliases.md). This example requires an existing alias called `current` with `is_write_index: true`.

```http
POST /current/_rollover/catalog-000002?dry_run=true
Content-Type: application/json

{"conditions":{"max_docs":10000},"mappings":{"properties":{"tag":{"type":"keyword"}}}}
```

Check `old_index`, `new_index` and `conditions["[max_docs: 10000]"]`. The condition is true at or above the live document count threshold. Replacements and deletions do not inflate that count. A preview never reserves a name. Both previews and unmet conditions return false for `rolled_over`, `acknowledged` and `shards_acknowledged`.

- The new name must be free even for previews. Existing names return HTTP 400. The local limit is 32 physical indexes.
- Supply mappings or match a [template](templates.md). A new index starts empty and has its own schema. No schema or documents carry over from the old index.
- Only `conditions.max_docs` is supported, as an integer from 0 to 9223372036854775807. Omitted or empty conditions allow an unconditional switch. The request body limit is 128 KiB.
- No automatic numbering, scheduled execution, retention policy, import marker, settings, extra aliases or follower writes.

## Execute

Coordinate with other administrators. A preview does not bind the next request to the same source. Send the same body without `dry_run=true` and include the explicit opt-in header. Any non-preview request without this header fails, even when a threshold is unmet.

```http
POST /current/_rollover/catalog-000002
Content-Type: application/json
X-RustSearch-Single-Target: true

{"conditions":{"max_docs":10000},"mappings":{"properties":{"tag":{"type":"keyword"}}}}
```

Check `rolled_over` and inspect `GET /_alias/current`. During publication the writer drains outstanding writes and rechecks the count. Requests awaiting admission can reach the new index. Continue using `require_alias=true` on supported writes. A competing operation may return 429. Reconcile before retrying. Alias metadata is local and stays outside snapshot replication.

## Recovery

The data directory requires exclusive ownership. The server publishes the new index directory before atomically replacing the alias file. On Unix it syncs the directory after each publication. A crash or I/O error between these operations can leave an unbound index and the original alias. The server never automatically adopts or deletes such an index. A failure syncing the alias directory after the rename can return 500 even though the running server has switched.

After a timeout, restart or failure, inspect the alias and both physical names before sending more writes. Confirm the storage is healthy. If the old binding remains, preserve any unbound target and investigate writes to it before choosing another fresh name. If the new binding is already visible, reconcile any outstanding writes before resuming. Never blindly replay a switch.

Run `node benchmarks/rollover.mjs RUST_PORT OPENSEARCH_PORT` on two disposable loopback servers. The probe checks the threshold, preview, name collision, write destination and retained old documents, then reports each engine's read target count.
