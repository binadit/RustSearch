# Check a local writer interrupted during publication

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On Unix, build the CLI and run the restart control with Node.js 22 or later.

```sh
cargo build --locked -p rustsearch-server
node benchmarks/commit-crash.mjs target/debug/rustsearch
```

The [probe](../benchmarks/commit-crash.mjs) starts a direct child with a
fresh temporary directory and a kernel-assigned IPv4 loopback port. It
accepts a CLI executable, never an address or existing data directory.
The control waits for the full write response and a clean shutdown.

To exercise two process interruptions, run this separately on an idle
machine. The probe sends SIGKILL only to its own disposable writers.

```sh
node benchmarks/commit-crash.mjs target/debug/rustsearch --kill
```

## What is checked

Each scenario uses one explicitly mapped physical index. The test records
a confirmed insert and guarded replacement, a stale write rejected with
409, a second insert and an acknowledged bulk delete of that second ID.
The same bulk also contains a create conflict (409), a mapping error (400)
and 16 successful creates. An HTTP 200 on the envelope alone does not count
as success. The test checks individual statuses, IDs and revisions.

A second bulk submits 128 new IDs in one request. The interruption scenarios
never consume its response body. The probe watches the local Tantivy files
and checks the committed sequence counter again after the writer exits.

| Observation before SIGKILL | Required recovery result |
| --- | --- |
| New nonempty segment dictionary, previous commit counter | No pending documents. The prior counter still applies. |
| New counter in meta.json | All 128 documents, in their assigned revision sequence. |

The counter comes from the RustSearch payload in the index's metadata.
This is a test of the current storage layout. Adapt the observation points
if that layout changes. The test requires the child to exit from SIGKILL.
Missing the requested boundary is a failure, even if the recovered contents
would otherwise be valid. Repeat on an idle machine if scheduling prevented
observing the boundary. The timing-sensitive mode stays opt-in. The probe
allows 10 seconds for a publication observation, 30 seconds per child and
90 seconds overall, with process cleanup on exit from each scenario.

On restart, the test compares every expected source, ID, version, sequence
number and primary term using multi-get. It also checks the absent deleted
and rejected IDs, the total live count and a filtered count. A stale
conditional write must still fail. A valid conditional update must use the
next sequence number and increment the document version. A second restart
checks all contents again.

## Limits

The earlier acknowledged operations must survive according to their final
state, including replacements and deletes. The second bulk has an uncertain
client outcome. A server may have sent a reply before termination even if
the client did not consume it. Inspect the affected IDs before retrying a
real interrupted request.

The file observations bracket publication. They cannot establish the exact
instruction interrupted, completion of a disk sync or durability after power
loss. The operating system and its page cache remain active. This test covers
one process and one physical index. It does not exercise concurrent writers,
merges, rebuilds, hardware faults or recovery across machines.
