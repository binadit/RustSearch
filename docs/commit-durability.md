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
Tantivy commit. There is no separate replayable transaction log and no
hardware power-loss simulation in this test.
