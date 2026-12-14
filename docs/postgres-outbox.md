# Follow one PostgreSQL table on a local test system

RustSearch is designed as an alternative to OpenSearch for local full-text search.

This opt-in example creates its own `rs_feed.products` table in a **fresh,
isolated PostgreSQL database**. It delivers committed inserts, updates and
deletes to one new, dedicated RustSearch index. It does not install triggers
on existing tables, backfill another catalog, read WAL, coordinate distributed
writers or replicate schema changes.

## Reproduce the comparison

Build the current checkout and run as a non-root user with Node.js 22.13+,
`initdb`, `pg_ctl` and `psql` on PATH. The probe takes no connection strings.

```sh
cargo build --locked -p rustsearch-server
node benchmarks/postgres-outbox.mjs
node benchmarks/postgres-outbox.mjs --expiry
node benchmarks/postgres-outbox.mjs --snapshot
```

The [probe](../benchmarks/postgres-outbox.mjs) starts PostgreSQL in a private
directory with TCP disabled. It creates an authenticated RustSearch process
and a test relay on ephemeral IPv4 loopback ports. It compares PostgreSQL
acknowledgements with actual stored documents and verifies:

- A transaction takes the first ticket and commits after a second transaction
  was already indexed. Both changes arrive. A rolled-back insert leaves no clock.
- SIGKILL after a real index or delete commit, before acknowledgement, permits
  replay. A second dispatcher cannot claim the active feed.
- An injected invalid bulk item leaves only that item pending. A delete replay
  with a deliberately incorrect response version cannot advance the clock.
- Large signed integers, nulls and stable IDs survive changes. Reusing an ID
  continues its version sequence. A removed target cannot silently reappear.
- With `--expiry`, the probe restarts its private PostgreSQL server, waits 65
  seconds after deletion and checks that all three old events still exist but
  no request resends them. The document remains absent until a new insert.

## Snapshot catch-up on main

The optional `--snapshot` probe starts with 70 synthetic products. It inserts
them **before** creating the triggers in the same private setup transaction.
No writer can enter between those steps. The test never disables a trigger
and accepts no existing table, connection or trigger configuration.

The [snapshot helper](../tools/postgres-snapshot.sql) is a one-time extension
for that fixture. It uses the original outbox and dispatcher.

1. Choose and persist one UUID for the snapshot before starting. Call
   `rs_feed.capture_snapshot(uuid)` once. One PostgreSQL statement copies
   all products without a clock to a persistent staging table. Products with
   a visible clock already have an event history. Retrying with the same UUID
   returns zero and leaves the staged rows untouched, even after completion.
   A different UUID fails. The UUID identifies the operation and confers no
   permissions.
2. Call `rs_feed.backfill_snapshot(uuid)` once per transaction, committing
   each batch. Each call consumes up to 32 staged rows and returns the
   number consumed, including rows superseded by newer events. Stop at
   zero. Interrupted batches roll back their clocks, events and staging
   changes together. Resume with the original UUID.
3. Run the existing dispatcher during or after the backfill. Each snapshot
   row can create version 1 only when it wins the unique per-SKU clock.
   A racing insert, update or delete that claimed the clock first wins
   instead. Later changes on an already staged and queued key increment
   the same clock. A permanent clock prevents a stale snapshot candidate
   from recreating a deleted product.

The first capture is a full materialization in one transaction. Budget for
its duration, WAL, the full snapshot payload and retained outbox history.
The 32-row limit applies to subsequent backfill and delivery batches.
A snapshot payload above 32 KiB aborts capture. Keep the fixture schema
fixed and use the same exclusive target throughout. A zero backfill count
does not imply that delivery has caught up or that all source transactions
have committed. Keep dispatching new events. The fixture has no general
WAL reader, automatic snapshot scheduler or atomic cutover.

On PostgreSQL 16.15 the probe observed a blocked second batch through
`pg_blocking_pids` before releasing the transaction holding the earliest
ticket. It also checked a rolled-back batch, updates and deletions on both
sides of the batch boundary, a new product, a dispatcher crash after an
HTTP commit and a PostgreSQL restart. Batches consumed 32, 32 and 6 rows.
The final checks compared all fields and external versions of 69 live
documents, confirmed two deletions and verified that retrying did not
extend the 73-event history or issue another bulk request.

## Try it manually

Use an isolated, trusted PostgreSQL Unix socket, an empty database called
`feed_demo` and a private local RustSearch writer on port 19264. Set
`PGUSER` for the database role. Use peer authentication or a private
`PGPASSFILE`. Set `RUSTSEARCH_TOKEN` through a secure environment provider
for the initial index creation. Never pass a password or token on the command
line. Keep the port and index name fixed across restarts.

```bash
psql -X -w -v ON_ERROR_STOP=1 -h "$socket" -p 5432 -d feed_demo -f tools/postgres-outbox.sql
psql -X -w -v ON_ERROR_STOP=1 -h "$socket" -p 5432 -d feed_demo <<'SQL'
INSERT INTO rs_feed.products(sku,label,amount,available)
VALUES ('000042','Travel bag',12900,true);
SQL
node tools/postgres-outbox.mjs "$socket" 5432 feed_demo 19264 products
node tools/postgres-outbox.mjs "$socket" 5432 feed_demo 19264 products --follow
```

The first invocation drains visible work until the first empty poll.
`--follow` polls every 500 ms when idle. Stop it with Ctrl-C. Retry the
same command after resolving transient failures. It stops on session loss,
unexpected responses, mismatched targets or unconfirmed items. Once the
index exists the dispatcher only needs read and write grants on that index.
Keep control tables and event history private to the trusted fixture owner.
Do not let other processes mutate them or write directly to the target.

## Delivery contract

The [trigger](../tools/postgres-outbox.sql) increments a persistent per-SKU
clock and stores the complete JSON document or a deletion marker in the
source transaction. The clock row also serializes concurrent writers for
that SKU. SKU changes and TRUNCATE are rejected. Use a tracked delete and
insert for a rename. SKU must start with an ASCII letter or digit and use
1 to 512 ASCII letters, digits, dots, underscores, colons or hyphens.
The JSONB text representation of each document must fit 32 KiB. An oversized
write aborts its source transaction. History is retained indefinitely, so
budget disk space for all versions including deleted data.

The [dispatcher](../tools/postgres-outbox.mjs) uses a PostgreSQL session advisory
lock and selects at most 32 events, one next version per SKU. Tickets only
schedule work. A late commit cannot fall behind a global checkpoint.
PostgreSQL emits the document as JSON text and version as decimal digits.
The client forwards both without rounding through a JavaScript number.
The target port, index and random ownership marker are bound before HTTP
creation. Every scoped bulk write includes the marker. It detects a missing
or replaced index, but is visible to mapping readers and grants no authority.

Delivery is **at least once**. Use `external_gte` only because a given SKU
and version always identify the same immutable operation. Equal-version
retries can change internal revision counters. The worker checks the item
operation, index, ID, version, status and result before confirming it.
A delete returning item status 404 counts only with `not_found`, the exact
version and no item error. An HTTP 404, unexpected 409 or mismatched version
never proves success. PostgreSQL advances each successful clock independently.
An older acknowledged event cannot be reselected even after RustSearch's
temporary deletion history expires. Source transactions spanning multiple
SKUs can become visible in separate batches.

**Recovery boundary.** A lost advisory lock does not fence an HTTP request
already submitted. Use one direct local writer with no queueing or replay
proxy. Before takeover after ambiguous loss, ensure the previous process and
all outstanding requests have stopped and reconcile stored IDs and versions.
A delayed old request delivered after a deletion marker expires can otherwise
restore stale data. Do not replay old snapshots, reset clocks or restore just
one side independently. If consistency is uncertain, rebuild into a fresh
destination from a verified source. This fixture has no automatic failover,
history pruning, dead-letter queue or cross-system transaction.
