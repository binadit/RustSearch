# Inspect the local worker queue

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `GET /_rustsearch/admission` on a local CLI started with
`--auth-file`. Send a dedicated `monitor` bearer token or an administrator token. Use the same credentials
for `HEAD`, which returns no body. Do not send parameters or a request
body. A successful response has `Cache-Control: no-store`.

```json
{
  "indexing_body_bytes": 2048,
  "indexing_body_peak_bytes": 16384,
  "worker_limit": 16,
  "workers_in_use": 16,
  "queue_limit": 160,
  "waiting": 27,
  "wait_timeout_ms": 250,
  "rejected": {
    "nonqueueable": 2,
    "queue_full": 0,
    "timeout": 1
  }
}
```

This example shows all 16 worker permits in use and 27 occupied waiting
slots. The response samples the semaphores independently. A permit covers
admission through worker completion, including time spent waiting for a
blocking thread. These numbers do not measure CPU utilization.

The `rejected` counters cover HTTP 429 responses from the shared worker
admission check. They count requests across the catalog, with no index
names, request paths, identities or search terms. Each rejection adds one
to exactly one counter.

| Counter | Reason |
| --- | --- |
| `nonqueueable` | The request could not wait and its admission threshold was not met, including a write refused with one worker free. |
| `queue_full` | All workers and waiting slots were occupied. |
| `timeout` | A waiting request did not acquire a worker permit within 250 ms. |

Compare successive samples to detect new rejections. Counters start at
zero when the catalog opens, including after process restart or local
failover. A disconnected waiter releases its slot without incrementing a
counter. Other rejection paths such as compression limits are outside
this report. The wait timeout does not limit query execution time.

The report needs no worker or queue permit and reads no index files.
It remains available when the worker queue fills, subject to normal
network and process availability. A 200 response does not imply free
search capacity.

## Access and verification

On main, use a separate line of the form `<64 lowercase hex characters> monitor` in the CLI auth file. This grant allows only GET and HEAD on `/_rustsearch/admission`. Keep it separate from admin and index grants. Older binaries reject this grant. Before downgrading, use a compatible grants file.

With CLI authentication enabled, missing or invalid credentials return
401 and index-scoped grants return 403. The CLI without an auth file and the
default embedded router both return 403. A point-in-time owner does not
grant access. Unsupported parameters or a nonempty body return 400.
Bodies over 1 KiB exceed the route limit.

Run `cargo test --locked -p rustsearch-server --lib --test admission`.
The router test reserves all worker and queue permits, exercises actual
search and metadata requests and checks the report after rejection,
cancellation, timeout, recovery and reopening. The Unix CLI test verifies
the access matrix over a temporary loopback socket.

Use the [local monitor](admission-monitor.md) to emit Prometheus text or detect new rejections over a short interval.

## Keep one slot available during indexing

On main, the admission check for document writes, updates and deletes,
both bulk routes and reindex needs two free slots. The check acquires
the pair atomically, releases one immediately and holds one during
execution. With 15 of 16 workers occupied, another such operation
receives HTTP 429 before dispatch. The `nonqueueable` counter increases.
A short read can still use the remaining slot. Under concurrent activity
a sample can briefly count both permits. All 16 remain usable by reads.

This is admission priority only. Metadata and other routes can also
occupy the last slot. It does not reserve CPU, memory, I/O or a lock
on an index. Limit concurrent ingestion and back off on HTTP 429.
Do not replay a whole acknowledged batch to retry individual item errors.

The `last_slot_stays_available_to_search_during_indexing` test holds
15 indexing permits and checks seven refusal paths, a search after
each refusal and successful indexing after a permit is released.

## Indexing request memory

On main, `indexing_body_bytes` sums decoded HTTP body lengths for admitted
document writes and both bulk routes. `indexing_body_peak_bytes` tracks
the highest overlapping sum since this catalog opened. Each charge lasts
from admission through the end of the blocking job, including parsing
failures. Disconnecting does not remove a charge from a running job.
A refused request has no charge. The sample and peak need not be taken
at the same instant.

These counts describe logical input bytes. They exclude bodies still
arriving, decompression buffers, allocation overhead, copies, reindex,
searches, response buffers and engine memory. Use OS measurements for
resident memory. Access is restricted to administrators and monitors.
A monitor can infer a single write's size on an otherwise idle server.
