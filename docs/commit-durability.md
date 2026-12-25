# Confirming an index write

RustSearch is designed as an alternative to OpenSearch for local full-text search.

For a document change in an existing local index, RustSearch waits for
Tantivy to commit the segment metadata, synchronizes the index directory,
then reloads the reader. A write succeeds only after all three steps.
One bulk commit pays for one additional directory sync, regardless of the
number of accepted documents. Rejected items do not consume revisions.

Tantivy 0.26.2 synchronizes segment files, synchronizes the directory
before replacing `meta.json` and flushes the temporary metadata file.
The extra sync confirms the directory entry **after** replacement.
Garbage collection can synchronize the directory too, but may skip it
when there are no files to reclaim.

## When a write returns HTTP 500 with error.type publication_uncertain

On main the server also writes the storage error behind an uncertain commit to standard error, for example a failed directory sync. The line names no document. The HTTP answer stays the same.

A commit error can occur after metadata replacement. The caller also gets
this error when directory sync or reader reload fails after commit. The
core reports `Error::PublicationUncertain` and disables the affected writer.
A reader may still show older data. Refresh alone cannot enable writes.

1. Pause writes. Do not retry the request automatically.
2. Check storage health and reopen the index through a controlled restart.
3. Reconcile each affected ID, its source, `_seq_no` and `_primary_term`
   against the intended change. A bulk request can fail at request level
   without item results. Earlier targets of a multi-index bulk request may
   already have committed independently.
4. Retry only changes known to be missing. Preserve the original revision
   condition on an increment. Repeating an unguarded increment can apply
   it twice. Prefer client-assigned IDs for imports that need reconciliation.

The same metadata sync runs during rebuild and deletion-history restore.
Discard unpublished staging indexes on error. Their files do not establish
whether a new index or generation became active.

## Scope of the test

Run `cargo test -p rustsearch-core --lib durability`. A wrapper around
Tantivy's on-disk directory records metadata replacement, caller-side sync
and reload. Separate tests interrupt each step after the rename, verify
that further writes and versioned exports are blocked and reopen the
index to check the revision and document. These are deterministic I/O
fault tests on temporary files. They simulate neither power loss nor
hardware write-cache behavior.

The guarantee depends on the filesystem and Tantivy directory backend.
On Unix the mmap backend calls `sync_data` on a directory handle. On
Windows its directory sync is a no-op. Background segment merges, parent
directory publication, replication and snapshot durability have separate
lifecycles outside this test.

### Mixed writes across metadata publication

The durability tests inject one failure immediately before the directory
wrapper calls the real metadata replacement, and another immediately
after it returns. A mixed write replaces a document, rejects an invalid
mapping, deletes another document and recreates a previously deleted ID.
The earlier failure leaves the prior metadata bytes intact. The later
failure exposes all accepted changes on reopen. Both errors report
`PublicationUncertain` and block further writes through the old writer.

The test checks the live sources, versions, active deletion markers,
primary term and sequence counter. It repeats the checks after rebuild
and after another reopen following a new write. Only the injected test
knows which side of publication failed. Recovery reads the published
Tantivy commit. This test uses no replayable transaction log and no
hardware power-loss simulation. A standalone writer can opt in to a
[live transaction log](translog.md) that resolves an interrupted batch
on restart.

## Standalone journal

The experimental Unix library module `rustsearch_server::journal` stores opaque batches in a separate private, durable directory. No CLI, catalog, HTTP write, voter or snapshot uses it automatically. Existing indexes and legacy commit payloads remain unchanged. Older builds cannot read this format. Keep the journal and its external checkpoint outside any catalog when rolling back software.

1. Initialize an empty directory with a stable nonzero 16-byte group. Use a single cooperating writer on a trusted local filesystem supporting directory locking and sync. Keep the directory and its parents stable. Store the returned tip separately in durable trusted storage before relying on it.
2. Append against the exact tip with a positive, nondecreasing term. Up to 256 batches of 1 to 65536 bytes fit. The library keeps all payloads in memory. Each numbered RSJ1 file includes the group, position, previous CRC and CRC32 over header and payload. The writer syncs the file, publishes without replacement and syncs the directory. Retain the new checkpoint externally before acknowledging a batch to another system.
3. After a publication error, drop the handle. Reopen with the last externally acknowledged checkpoint. Open checks the entire chain and that prefix and repeats directory sync. Only for initial bootstrap with no acknowledged writes, use `Checkpoint::genesis(group)` to check a possibly published genesis. Incomplete regular .pending- files are ignored. A missing prefix, unknown format or damaged record requires investigation.
4. Reconcile any extra visible suffix with the authoritative input before retry or replay. Visibility alone cannot establish commitment. Rebuild only into a fresh target from a verified prefix. The test replays versioned synthetic updates and deletes into independent new indexes and checks both after reopening. It never rewinds the original target.

CRC detects accidental damage. A stale external minimum cannot detect loss of a later suffix. There is no authentication, automatic rollback, truncation, consensus or power-loss certification. Run `cargo test --locked -p rustsearch-server --lib journal`.

Use `records_through(saved_checkpoint)` for a verified prefix. `records()` exposes the entire visible log for reconciliation, including unacknowledged batches. Replay checks logical values and external versions. Internal revision IDs are assigned anew and deletion retention starts again. If interrupted before genesis with only a pending file, preserve that directory and bootstrap in a new empty directory only after establishing that no writes were acknowledged.
