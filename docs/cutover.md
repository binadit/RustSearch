# Rehearse a local cutover and rollback

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Run this synthetic acceptance test only against a disposable, unauthenticated
OpenSearch instance on 127.0.0.1. It was tested with OpenSearch 3.9.0 and
Node.js 26. The [fixture](../benchmarks/cutover.mjs) starts a separate
authenticated RustSearch CLI on a random loopback port. It never uses an
existing RustSearch catalog, credentials or application traffic.

```sh
cargo build --locked -p rustsearch-server
node benchmarks/cutover.mjs 19263
```

The port argument selects OpenSearch. The fixture creates a randomly named
index on each engine. In normal cleanup it removes only the OpenSearch
index it created, stops its own CLI and removes its private temporary
directory. An abrupt termination can leave test data behind.

## Source and checks

A private append-only NDJSON log describes ten synthetic writes. Each
line is flushed to disk before projecting the event. Both engines consume
the same ordered changes, including deletions, with the event sequence
as the external document version. Each independent in-memory cursor
advances only after the engine confirms the expected ID and version.
The fixture explicitly refreshes each updated index before searching.

Before sending reads to an engine, the test checks its cursor against the
log and compares five real search responses with an independent replay of
the source. These cover all records, an exact category, a numeric range,
a one-word text match and an absent category. Each query requests all
fixture matches sorted by a unique numeric rank. The fixture compares
exact hit totals, ordered IDs and complete source objects. It also checks
individual GET results, versions of live IDs and absence of deleted IDs
at synchronization checkpoints.

Each routing step issues 50 HTTP search requests in addition to those
checks. For requests numbered 0 through 49 the router computes
`(37 * request) % 50`. It selects RustSearch for buckets below half
the requested percentage. At 10 percent, each of the five query shapes
goes to RustSearch once. Every response is checked against the log.

## Expected sequence

| Log position | Event or gate | OpenSearch reads | RustSearch reads |
| --- | --- | ---: | ---: |
| 3 | Both engines contain the initial records | 50 | 0 |
| 6 | RustSearch is stopped while the source updates, deletes and inserts one record each | 50 | 0 |
| 6 | Restart the same catalog, reject stale results, catch up and begin shifting traffic | 45 | 5 |
| 6 | Route half the reads to each engine | 25 | 25 |
| 6 | Complete the read cutover | 0 | 50 |
| 9 | After cutover, update, delete and insert again while the old projection is paused | 0 | 50 |
| 9 | Refuse premature rollback, catch up OpenSearch and route all reads back | 50 | 0 |
| 10 | Append another record after rollback and recheck both engines | 50 | 0 |

The expected outcome is 400 routed reads, two rejected stale routes and
four final live IDs on both engines. The two deletions must stay absent.
A failure exits nonzero. The initial and final live counts alone would
miss an update or a delete paired with an insert.

## Boundaries

This is a test harness with staged writes between fixed batches. Its
router does not control any running application. Stopping RustSearch is
a controlled process outage. The old engine stays running until final
verification. Neither the test cursors nor the router configuration
survive loss of the harness. It does not reconcile ambiguous write
acknowledgements, test concurrent source writers, compare relevance
scores or measure capacity. Production adoption needs independent
durable checkpoints, access checks, replay and failure procedures, and
an agreed retention period for the previous installation.
