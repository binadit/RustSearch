# Store incremental local rs2 backups

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use [tools/backup-rs2.mjs](../tools/backup-rs2.mjs) with Node.js 22.13 or
newer on Linux or macOS. Start from complete, immutable, trusted copies
of [rs2 snapshots](replication.md). Do not point the command at a live
feed. Every export from the publisher is still a full snapshot.
Incremental storage begins only after the snapshot is frozen.

## Create and reconstruct

Use an exclusive local workspace, a filesystem supporting hard links and
directory sync, and a pre-created empty store owned by the operator with
mode 0700. Use physical paths without symlinks, including all ancestors.
On macOS, `pwd -P` resolves the physical working directory. Do not share
the store, source files, staging parent or output parent with concurrent
writers. The tool does not lock these paths against replacement.

```sh
umask 077
mkdir -m 700 store
node tools/backup-rs2.mjs save first.rsnap store
node tools/backup-rs2.mjs save second.rsnap store
```

Record each successful `manifest` digest separately in trusted storage.
The result also reports original `bytes`, logical `chunks`, unique
`new_bytes` stored as chunk payloads and `reused_bytes` including
duplicates. These counters exclude manifest and filesystem overhead.
To reconstruct, set `MANIFEST` to the required 64 lowercase hex characters.
Use a new snapshot file outside the store and a new data directory.

```sh
node tools/backup-rs2.mjs restore store "$MANIFEST" recovered.rsnap
rustsearch --restore recovered.rsnap --data recovered-data
```

Reconstruction verifies all referenced bytes. The RustSearch CLI still
needs to validate the schema and actual documents. Confirm the restored
state and reconcile later writes before switching traffic.

## Format and publication

- Store entries are private mode 0600 files. A chunk named `c-<sha256>`
  contains unmodified snapshot bytes. A new chunk starts before a record
  that would cross 64 KiB. Once a block reaches 8 KiB, a line whose CRC32
  has its low five bits clear also ends the block. Longer records occupy
  their own chunk. This lets boundaries align again after a local change.
- A manifest named `m-<sha256>` is compact UTF-8 JSON followed by LF.
  Keys in order are `format` (the string `rs2-chunks-v1`), `bytes`, `sha256`
  of the original file and `chunks` (ordered chunk digests). A manifest
  digest covers that complete encoding, including LF. Each manifest is
  independent of older manifests but can share their chunks.
- Saving checks rs2 record framing, basic row shapes, the original
  trailing CRC32 and source stability. Existing chunks must match their
  hashes. Staging is private, next to the store. A failed input check
  publishes nothing. On success, synchronized new chunks are linked
  exclusively into the store. The directory is synchronized before
  linking the manifest and again afterwards. The tool never overwrites
  existing objects. A repeated save verifies and reuses matching objects.
- Restore verifies the manifest against its supplied digest, checks each
  chunk and rechecks the reconstructed rs2 structure, CRC, full digest,
  length and chunk order before linking a complete file exclusively.
  A sibling staging directory and the output must be on the same local
  filesystem. Leave room for the staging bytes.

Exit 0 prints a JSON result. Exit 1 means invalid input or an unavailable
operation before new publication. Exit 2 means publication is uncertain
after one or more successful links. Inspect the destination before any
retry. A failed directory sync can leave a complete file visible.
Interrupted saves can leave unreferenced chunks or private staging files.
No automatic collection, repair or deletion of stored objects runs.
Never remove a shared chunk based on one expired backup.

## Limits and evidence

Each input is at most 256 MiB with at most 32 indexes, 8 MiB per line
including LF and 32,768 chunks. Each JSON line permits 64 nested
containers and 262,144 structural tokens. Manifest input is capped at
3 MiB. Source documents and deletion history remain in clear text.
Immutable naming here is an application convention. File owners can
still modify content. Hashes cannot authenticate an untrusted manifest
digest. This is local storage without encryption, remote replication,
retention policy or protection against loss of the device.

Run `node benchmarks/backup-rs2.mjs target/debug/rustsearch`. The test
starts an authenticated disposable CLI, freezes two snapshots separated
by one insert, verifies both reconstructions byte for byte and opens
both through offline CLI restore. The fixture checks existing-file
refusal, invalid framing, symlinks, missing or corrupt objects and
directory sync failure before and after publication.

On macOS arm64 a 512-document snapshot occupied 378,768 bytes. The next
snapshot had 513 documents and 378,799 bytes. It reused 258,976 payload
bytes and added 119,823. A third save of the unchanged second snapshot
added no payload bytes. Reuse depends on document ordering, segment
merges and data shape. Measure it on representative disposable data.

To bring a restored copy forward to a later snapshot without rebuilding it, see [incremental restore](advance-rs2.md).

For a second offline store, see [verified transfer](transfer-rs2.md). Network transfer uses a full snapshot even when the receiver reuses stored chunks.
