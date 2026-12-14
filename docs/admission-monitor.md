# Monitor local worker admission

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use Node.js 22.13+ on Unix with an authenticated RustSearch CLI. The optional
adapter requests [admission statistics](admission.md) on `127.0.0.1` and
writes Prometheus text to stdout. It opens no listener and writes no files.

## Run

Supply only the port of a trusted local RustSearch process. Loopback HTTP
does not authenticate the server. A different process listening on that
port could receive the credential. Use a protected local environment and a
separate revocable `monitor` token on main. Grant it on its own auth-file line. Keep this credential away from other users and metrics collectors.

The token file must be a regular file owned by the invoking user, mode
`0600`, with one link. Its content is exactly 64 lowercase hex characters
with an optional final LF. Use a private parent directory. Do not pass an
auth grants file, a token on the command line or a URL.

```sh
node tools/admission.mjs 19264 /private/path/monitor-token
node tools/admission.mjs 19264 /private/path/monitor-token --compare-ms 5000
```

The first command takes one sample. The second takes two samples with
100–30,000 milliseconds between the first response and the next request.
It emits only the latest values plus two comparison gauges.

| Exit | Meaning |
| ---: | --- |
| 0 | Valid sample or no observed increase |
| 1 | Invalid input, access failure, timeout or invalid response. No metrics emitted |
| 2 | New rejections observed. Metrics on stdout and a fixed warning on stderr |

Each request has a three-second deadline, an 8 KiB header limit and a
4 KiB JSON body limit. Redirects, compressed responses and HTTP debug
logging are rejected. The adapter does not retry, follow redirects or
retain state between invocations.

## Read the metrics

All metric names start with `rustsearch_admission_`. Gauges report
`worker_limit`, `workers_in_use`, `queue_limit`, `waiting` and
`wait_timeout_seconds`. The `rejected_total` counter uses the fixed
`reason` labels `nonqueueable`, `queue_full` and `timeout`. It covers
only rejections from the shared worker admission check. The adapter
compares unsigned 64-bit counters exactly before printing them. A metrics
backend using floating-point values may round large integers.

In comparison mode, a decrease in any counter sets `reset_detected` to 1.
The adapter assumes a new catalogue reset all three counters together.
Any nonzero second counter then sets `rejections_increased` to 1. Without
a visible reset, an increase in any counter triggers the same warning.
A zero second sample after a reset produces no rejection warning. Events
before the reset cannot be reconstructed. Multiple restarts, counter
wraparound and resets followed by a return to the previous or higher
values cannot be reliably distinguished using two samples.

After building the release CLI, run `node benchmarks/admission.mjs`.
It starts a disposable process and a loopback fixture server to test
authentication, bounded reads, counter changes and reset handling.
