# Compare two local snapshot generations

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use this optional Node.js 22.13+ Unix probe to detect a stalled snapshot transfer between a [local publisher and follower](replication.md). A follower reading a valid old snapshot can report no error even after the publisher has moved on.

## Access

Run only as an authorized operator on a trusted host. Confirm both authenticated processes and their ports before each use. Loopback HTTP does not authenticate the server. An unrelated process listening on a reused port could receive the credential.

On an authenticated CLI the status route requires administrator access. The admission-only `monitor` grant and index grants cannot read it. Use distinct, explicitly authorized credentials for the two processes. The probe never retries with a different grant. Avoid giving administrator credentials to a metrics collector. Where needed, run the probe privately and expose only its output.

Each token file must contain 64 lowercase hex characters with an optional final LF. Use an owner-only directory and a regular file owned by the invoking user with one link and mode `0600`. Keep tokens out of arguments and logs. A grants file is unsuitable.

```sh
node tools/replication.mjs 19264 /private/path/primary-token 19265 /private/path/replica-token
```

The only request is `GET /_rustsearch/replication` on the two specified, distinct ports at `127.0.0.1`. Each sample reads the primary, the replica, then the primary again. Unless it observes an error or stable match, it waits 1.5 seconds and takes one more sample. Each request has a three-second deadline and limits of 8 KiB for headers and 4 KiB for the JSON body. Redirects, compressed bodies and Node HTTP debug logging are rejected.

## Interpret the result

A successful measurement writes one Prometheus sample with a fixed state label, for example `rustsearch_replication_sample{state="mismatch"} 1`. Neither credentials nor generation IDs appear in output.

| Exit | State | Meaning |
| ---: | --- | --- |
| 0 | matched | All three generation IDs in one sample agreed without a reported error. |
| 1 | No sample | Check arguments, credentials, connectivity, node roles and response format. |
| 2 | mismatch | Both samples found the same stable primary generation and the same different replica generation. |
| 3 | changing | Generations changed during observation and no stable match was established. Repeat when writes settle. |
| 4 | error | At least one node reported a replication error in a complete sample. |

Generation IDs are opaque. A mismatch can reflect a normal rebuild, a stalled transfer or a misconfigured pair. Alert on repeated mismatches beyond the expected transfer and rebuild time for your workload. Investigate sustained inconclusive measurements separately. A match proves neither that the latest acknowledged write has been exported nor that the contents are current. Verify a known record and version on both processes before switching traffic. There is no estimate of seconds or writes behind and no automatic restart or promotion.

Run `node benchmarks/replication-monitor.mjs target/debug/rustsearch` for private loopback tests covering healthy and interrupted delivery, missing snapshots, recovery, authorization, changing generations and invalid responses.

The test keeps the same publisher and follower running for two delivery
interruptions. Each time it checks a stable mismatch (exit 2), removes the
follower's input snapshot and checks the reported error (exit 4). During
the second outage the last good document remains readable at version 1.
The fixture then delivers the new file atomically. The follower must
recover without a restart, the monitor must report a match (exit 0) and
the document source and version must agree with the corresponding write.
The fixture supplies the replacement file. The monitor only observes.
