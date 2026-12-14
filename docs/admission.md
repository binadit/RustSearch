# Inspect the local worker queue

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `GET /_rustsearch/admission` on a local CLI started with
`--auth-file`. Send a dedicated `monitor` bearer token or an administrator token. Use the same credentials
for `HEAD`, which returns no body. Do not send parameters or a request
body. A successful response has `Cache-Control: no-store`.

```json
{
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
| `nonqueueable` | All workers were occupied and the request could not wait, for example a bulk write. |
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
