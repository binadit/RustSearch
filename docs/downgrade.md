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

## Native Linux upgrade and rollback, 16 December 2026

On Linux x86_64 the same drill passed with the published v0.2.0-beta.1
executable as the rs1 writer and a release build from 4138436 as the rs2
writer. The test ran under Node 22.16.0 in a disposable, unprivileged
systemd service with a private network and tmpfs. To repeat, verify the
Linux x86_64 archive against the pinned installer, extract the beta binary
as `legacy`, then run the command above with the rs2 binary first. These
are SHA-256 digests of the tested files:

| File | SHA-256 |
| --- | --- |
| Beta archive | `c61a5ef3b2bbfc9ecf4ff8b11efb51e3c8addd0e7b91d27af2e491c696a78b92` |
| Beta executable | `c7def111560aaafbc454356b85a1f9b82e5f7ebb7db40b53ac3108a0949dae3e` |
| rs2 executable | `471a33c9f79a9b7228e8d43bfabd068ad56f25cf31051442ababa76c10eac927` |
| Drill | `fb6227ea7e1f8b45e3790f4994e163421d3e044eefb78c67d3ca6222fb3cb7f8` |

The beta refused the rs2 snapshot. Recovery from the original rs1
checkpoint rejected three invalid batches and replayed all five
acknowledged events. After restarting the beta, all four live documents
and the expected absence matched. This checks data recovery for the
specified pair of binaries. Package replacement and rollback of a
running production service require separate validation.
