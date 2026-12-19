# Live transaction log on main

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Start a standalone Unix writer with `--translog` to log every document
batch before its index commit. A batch that was durable in the log when
the process stopped is applied when the writer reopens. A batch that
was committed keeps its revision tokens. The option is off by default
and the published beta does not have it.

```sh
rustsearch --data "$HOME/.local/share/rustsearch/data" --translog
```

The option excludes `--failover`, `--publish`, `--follow`, `--restore`
and `--verify-index`. It covers single-document writes, partial updates,
checked increments, deletes, scoped bulk and global bulk on ordinary
physical indexes. Data stream generations are not logged. HTTP requests
and responses keep their existing format.

## What one write does

1. Under the per-index write guard the server encodes the accepted
   changes with their versions. It writes one checksummed record into
   `index-NAME/translog/`, synchronizes the file, publishes it without
   replacement and synchronizes the directory.
2. The index commits the batch as before. See
   [commit confirmation](commit-durability.md).
3. The server replaces the 60-byte `applied` file with the record
   position and the committed sequence clock, synchronizes the directory
   and removes the record. Only then does the client get a success.

At rest the directory holds only `applied`. A record is one RSJ1 frame
as used by the [standalone journal](commit-durability.md#standalone-journal).
It carries a random per-index group, its position, the CRC of the
previous record and a CRC32 over header and payload. One encoded batch
can take 64 MiB. A larger batch returns HTTP 413 before any change.

## What a restart resolves

At most one record can lack a saved position. On open the server
compares the saved clock with the committed index.

| Found on open | Action |
| --- | --- |
| No record and equal clocks | Nothing to do |
| A record and equal clocks | Apply the batch, then save the position |
| A record and a clock that advanced by at most the batch size | The commit already landed. Save the position without applying again |
| A record the index rejects as invalid | Withdraw the record |
| Anything else | Refuse to start |

One commit publishes a whole batch, so a moved clock proves the batch
landed. The writer reports one line on standard error for each batch
it applied. It never prints index names, IDs or sources.

A damaged `applied` file, a gap, an extra record, a clock behind the
saved position or a clock that moved without a record all stop startup.
This also catches an index directory restored from an older copy, or one
written by a process that did not use the log. Investigate before
changing anything. Never delete a record to get past the check.

## Errors while running

A failed log write, a failed position update or an uncertain index commit
returns HTTP 500 with error.type publication_uncertain. The record stays
in place and later writes to that index get the same error. Reads and
other indexes continue. Restart the writer to resolve the batch, then
compare the affected IDs, versions and sources with the intended change
before any retry. After such an error the batch may be applied on
restart even though the client saw a failure.

Two cases resolve without a restart, because the running index shows
that the batch landed. After a failed position update the next write
saves the position first. If a [generation switch](publication.md)
became visible but its directory sync failed, the next write that
passes the retried sync does the same.

Every other failure precedes the commit. The server withdraws the
record and returns the original error.

## Enable, adopt and disable

- A catalog can switch to `--translog` at any clean start. Each
  existing index without a log gets one at its current clock. New
  indexes, reindex destinations and rollover targets get one before
  they accept writes. Their initial content is already committed.
- Once an index has a log, a start without `--translog` fails. Writes
  outside the log would leave the saved position behind the index.
- To stop using it, start once with `--translog`, check that the
  writer reports no error and stop it cleanly. Then remove each
  `index-NAME/translog` directory while the server is stopped. A
  removed directory cannot be told apart from a new index, so an
  unresolved record deleted this way is lost without notice.
- An older build ignores the directory and does not maintain it.
  After running an older build on the data, remove the directories
  before returning to `--translog`.
- Deleting an index retires its log with it. Snapshots and
  `--restore` do not carry logs. A restored catalog adopts new ones.

## Limits

This is an intent log for one local writer. It keeps no history after
a position is saved, so it cannot rebuild an index, feed a follower or
serve as a backup. It shares the disk of the index. The fixed record
term 1 is reserved for later election work and authorizes nothing.
CRC detects accidental damage and offers no authentication.

Applying a batch again restores the same sources and versions. It
assigns new `_seq_no` values and restarts deletion retention, which is
safe because that batch was never acknowledged. Refresh tokens after an
uncertain write.

Each write adds two file syncs, two directory syncs, one link, one rename and
one unlink. On a shared Apple Silicon Mac with a debug build, 300
sequential single-document writes took a median of 88 ms without the
log and 108 ms with it across two runs each. Treat this as an
indication only and measure on the target hardware.

## Tests

```sh
cargo test --locked -p rustsearch-server --lib translog
cargo test --locked -p rustsearch-server --test translog
cargo build --locked -p rustsearch-server
node benchmarks/translog-crash.mjs target/debug/rustsearch
```

The library tests return from a write exactly after the record is
durable and exactly after the index commit, then reopen the catalog.
They also cover a rejected batch, a failed log directory sync and the
late generation confirmation. The integration tests cover mapping
growth, mixed bulk results, adoption, reindex, rollover, index
deletion, the pinned mode and a changed bit in every byte of `applied`.

The [probe](../benchmarks/translog-crash.mjs) sends SIGKILL to a
private child during a write for at least ten rounds over two
indexes. Two rounds in three stop it at a random point and the third
stops it before it can log the request. After each reopen it checks every
acknowledged source, version and revision token, the live count and
that the interrupted batch landed whole or not at all. It continues
until at least one batch was applied from the log and one never
started.

Process loss is not power loss. These tests do not exercise a device
write cache, a torn sector or a filesystem that reorders metadata.
Hardware power-failure testing remains open.
