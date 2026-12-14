# Rehearse a downgrade from rs2 to rs1

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Run this drill with two trusted local executables and Node.js 24 or newer.
The first executable must publish rs2. The second must support rs1 and reject
rs2. Use a separate build directory for each checkout and keep both binaries
for repeatable testing. The legacy reference is commit `5c98549`.

```sh
node benchmarks/downgrade.mjs /path/to/current/rustsearch /path/to/legacy/rustsearch
```

The [drill](../benchmarks/downgrade.mjs) uses private temporary storage,
synthetic records, fresh credentials and ephemeral loopback ports. It accepts
no existing dataset or service address. Each snapshot is published while all
writes are paused. The legacy process only opens legacy data or a clean
restore of its own snapshot. It never opens the upgraded data directory.

## Recovery gate

1. Preserve a trusted rs1 snapshot and the corresponding authoritative event
   offset before upgrading. In this example that offset is 40. Retain the
   original binary, compatible schema and independent configuration backups.
2. The upgraded writer acknowledges events 41 through 45. They replace a
   document, delete another, add a new ID, delete and reuse an ID. Stop all
   writers and capture the final committed source offset before recovery.
3. Confirm that the legacy binary rejects the rs2 backup. Restore the saved rs1
   snapshot to a fresh directory and verify the baseline. Both the baseline
   and the final dataset contain four documents. Counting alone misses changes.
4. Preflight the complete ordered source interval before issuing writes.
   The fixture rejects a missing tail, a sequence gap and an unsupported
   operation in the final position. It verifies the baseline again afterwards.
5. Apply full document replacements and explicit deletes in order with one
   writer. Compare IDs, absence of deleted IDs, exact source values and counts
   against an independent expected dataset. Repeat after a cold legacy restart.
   Keep external traffic paused until your own reconciliation passes.

## Stop conditions and limits

Never skip an unsupported event, silently discard fields or infer a missing
change from a count. Keep the upgraded copy and the original source log.
Stay on a compatible version until the source can supply verified full
after-images or an audited conversion. If replay is interrupted or a write
has an uncertain outcome, isolate that destination and restart from the
verified baseline in another fresh directory. Do not retry increments blindly.

This is a fixed fixture with a single physical index, text, boolean and
JavaScript-safe integer values. It assumes a trusted source, an exact offset
boundary and exclusive access. It does not derive events from RustSearch,
offer a production replay tool or prove compatibility with arbitrary schemas.
An rs1 snapshot omits version history. Re-establish versioning and writer
fences separately before serving clients. Do not reuse old revision tokens.
Check aliases, access controls, templates and other configuration independently.
See [snapshot compatibility](replication.md) and [rs2 recovery](restore-drill.md).
