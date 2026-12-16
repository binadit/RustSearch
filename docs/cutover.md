# Rehearse a local cutover and rollback

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Run this synthetic acceptance test only against a disposable, unauthenticated
OpenSearch instance on 127.0.0.1. It was tested with OpenSearch 3.9.0 and
Node.js 26 on macOS. Run on Unix with directory fsync support.
The [fixture](../benchmarks/cutover.mjs) starts a separate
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
as the external document version. Each projection runs in a separate
Node.js process with its own on-disk checkpoint.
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

## Restart and replay

Before a write, the worker stores an intent with the last completed offset
and a pending flag. After confirmation it advances the offset and clears
the flag. Each record is written to a new file, flushed, atomically renamed
in the same directory and followed by a directory fsync. Records bind the
source UUID, engine role, index name, unique target marker and SHA-256 of
the JSON event prefix, including any pending event. Each worker reads the
checkpoint from disk and checks the live mapping marker before projecting.
The marker survives the RustSearch restart even when its loopback port changes.

For one update and one deletion on each engine, the test kills two
successive workers with SIGKILL. First it stops a worker after persisting
the intent but before sending the write. It checks the pending offset and
the prior live source and version. Then it stops the retrying worker after
the engine response but before checkpoint advancement. The same intent
must still be pending, with the update or deletion now visible. A fresh
worker resumes again. This exercises eight process interruptions in total.
For an already applied update it requires an
exact match on ID, source object and external version. For a missing deleted
ID it reissues DELETE with `external_gte` and the event version. Both engines
must return `not_found`, the correct ID and that exact external version.
A newer retained version conflicts and fails the run. This reasserts the
tombstone even if the previous one expired. It does not infer a historical
delete version from a missing GET or promise unchanged internal sequence
numbers. Other writes use strict `external` ordering.

The fixture also rejects an altered pending event, a different source UUID
and an incorrect identifier for the actual live index. The two identity
checks run in fresh workers against each pending deletion. The saved offset
and intent must remain unchanged.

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

## Simulated acceptance

The old projection remains available after full cutover, through rollback
and the additional write. The rehearsal refuses retirement without approval
and with approval for a previous checkpoint. At position 9 the test saves
a simulated approval for both verified projections. It stops RustSearch,
appends event 10 and restarts the same catalog. Both checkpoint files
still match the approval, but the source log has advanced. The test
requires rejection against the current log head before checking live
documents. It repeats the rejection after one and then both projections
catch up. Between these steps it temporarily supplies an approval for
position 10 while RustSearch is still at 9. The incomplete projection
blocks retirement. The test restores the original approval for the last
rejection and checks a mixed approval for positions 9 and 10. Only a fresh simulated decision bound to both
completed checkpoints at the current log head passes. The fixture
rechecks both identities and contents before
removing the disposable OpenSearch index. This gate simulates an operator
decision. It does not authorize retirement of an existing installation.
On test failure, fixture teardown independently checks the random marker
before cleaning up its own temporary index.

## Boundaries

This is a test harness with staged writes between fixed batches. Its
router does not control any running application. Stopping RustSearch is
a controlled process outage. The old engine stays running until final
verification. Only projection workers are crash-tested. The parent
router remains in memory. Approval is stored in the private fixture,
which is removed after the run. There is one projector per target, no concurrent
source or admin mutations and no authentication of checkpoint contents
against tampering. Marker checks are separate from writes. This test does
not measure relevance, capacity, host power loss or rollback of a live
installation. Production adoption needs durable coordination, access
checks, replay and failure procedures, and an agreed retention period for
the previous installation.
