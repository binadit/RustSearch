# Directory sync failures after publication

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On Unix, a rename can make a change visible before the containing directory
has been synced. The server reports HTTP 500 with error type
`publication_uncertain` when this confirmation fails for physical index
creation, deletion, reindex publication, alias changes, alias rollover or a
dynamic mapping generation switch. The affected request may already be visible.
A later request can also receive this error before it starts a mutation.

## Recovery

- Check storage health and available space. Read back the physical index,
  alias target, mapping, document IDs and versions before retrying. Do not
  blindly repeat increments, auto-ID writes or rollover. Global bulk can
  commit earlier indexes before a later index fails.
- A failed catalog sync blocks further physical index writes, including bulk
  and writes through aliases, until a retry successfully syncs the catalog.
  A failed generation sync blocks writes to that index only. The next write
  retries the pending sync under the same catalog or generation locks used
  for publication. Reads remain available. Refresh only reloads readers.
- Reopening the catalog syncs its directory and the roots of physical indexes
  using `CURRENT`. If these syncs fail the server refuses to open.
- A failed generation confirmation keeps the previous generation on disk.
  An unconfirmed physical index deletion leaves its contents outside the
  active namespace in a hidden `.deleted-*` directory. A failed rollover
  can leave an unbound index. A successful retry of the sync does not reclaim
  these files. Stop the server, preserve a backup and reconcile the active
  mapping and data before any manual cleanup.

## Verification and limits

Run `cargo test --locked -p rustsearch-server --lib publication::tests`.
The tests inject faults at the directory sync boundary, inspect live state,
reopen the same test data, and pause a successful retry to check that a
newer rename cannot race the pending flag reset.

These checks cover server publication on a local Unix filesystem. They do
not simulate power loss, prove underlying device persistence, or add a
transaction log. Other metadata protocols, data stream lifecycle operations,
replication and the search engine's own segment commits have separate
failure boundaries. Directory sync is a no-op on non-Unix platforms.
