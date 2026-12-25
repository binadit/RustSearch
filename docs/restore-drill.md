# Measure local recovery from a frozen snapshot

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Run [the restore drill](../benchmarks/restore-drill.mjs) with Node.js 24
or newer and a trusted local RustSearch CLI. The script starts its own
authenticated processes on 127.0.0.1 with random ports. It creates private
synthetic data, fresh credentials and one rs2 snapshot in a temporary
directory. It accepts no server address or existing data directory.

```sh
node benchmarks/restore-drill.mjs target/debug/rustsearch
```

With no argument the script looks for the debug CLI under
`CARGO_TARGET_DIR` or the repository's `target` directory. Normal cleanup
stops all children and removes the temporary tree.

## Recovery boundary

1. Write 1,000 explicit IDs, restart the writer in publishing mode and
   verify the data. Freeze an independent copy of the complete startup
   snapshot. One document carries external version 88.
2. Replace one record, delete another and insert a new ID. Require all
   three acknowledgements and read back the latest state. Stop the
   publisher. The experiment restores the **frozen copy**, even if a newer
   generation reached the feed.
3. Run offline `--restore` into a fresh path. RustSearch creates the data
   directory itself. Even an empty existing destination is unsuitable.
   Start the restored CLI with separately supplied credentials. Check the
   live count, a text query, all 1,001 candidate IDs, their source objects
   or absence, and the known external version.
4. The restored state has 1,000 records, just like the final source state.
   The earlier value and deleted record return. The later insert is absent.
   Those three acknowledged writes are outside the backup. A count alone
   cannot reveal any of these differences.
5. Reject the old writer's revision with HTTP 409. Fetch fresh revision
   tokens, replay the replacement conditionally and reject reuse of the
   same guard. Replay the delete with a fresh guard and use create-only
   semantics for the insert. Verify the reconciled data, stop the CLI and
   check refusal of both an in-place restore and a damaged snapshot with
   a stale CRC. Confirm the damaged restore published no destination.
   Restart the reconciled writer and repeat the content and stale-token checks.

6. Publish from the recovered writer into a fresh feed. Start two followers
   with separate, previously absent data paths. Require both to report the
   writer's generation, reject deletion with HTTP 403 and match the full
   reconciled state, including the missing ID and external version. Stop
   all three, restart with the same paths and repeat the checks. The output
   must show two verified replicas, two replica restarts and four refusals.

A failed assertion exits nonzero. On success stdout contains one JSON
line. The first four recovery timings use a monotonic clock starting immediately
before launching the offline restore command. They are cumulative.

| Metric | End of measurement | Median ms | Observed range ms |
| --- | --- | ---: | ---: |
| `restore_ms` | Restore process exited successfully | 213.3 | 144.3 to 426.8 |
| `verified_ms` | New writer started and all checkpoint reads verified | 275.3 | 205.2 to 495.4 |
| `guarded_write_ms` | First replacement with fresh guard acknowledged | 392.8 | 294.6 to 757.7 |
| `reconciled_ms` | All three later changes replayed and verified | 582.3 | 470.5 to 1188.7 |

Three consecutive runs on macOS arm64 with a local debug binary and
73,454-byte snapshots produced these measurements. The fixture size can
vary slightly with metadata. The separate `freeze_to_last_ack_ms` interval
measures the time from the completed backup copy to the acknowledgement
of the final test write. It ranged from 228.6 to 1105 ms. The later
restart and refusal checks are outside the four recovery timings.

The two additional timings each start immediately before launching the
recovered publisher and end after checking all three processes. They exclude
shutdown. In three separate local debug runs, `publish_and_verify_ms` ranged
from 497.9 to 738.5 ms with fresh followers. `restart_and_verify_ms` ranged
from 479.7 to 781.3 ms with existing paths.

## Limits

This small local experiment demonstrates a chosen recovery point and
the need for a separate source of later changes. It reconstructs those
changes from known synthetic inputs. It does not retrieve a real change
log or recover missing writes from the snapshot itself. It cannot
establish a production recovery objective, a bound on replication lag
or a maximum amount of data loss. Disk caches were uncontrolled.
Transfer time, failure detection, incremental and remote backups,
multi-host recovery, quorum and downgrade behavior are outside the experiment.
Keep snapshots private and trusted. See [replication and recovery](replication.md)
for compatibility, exclusions and operational safeguards.

## Rehearse recovery through a separate peer

First test a private duplex pipe with a second local process. Both CLIs
must support rs2. The recovering CLI must also support `--publish-bound`.
Use the same revision of the test scripts on each side.

```sh
node benchmarks/restore-drill.mjs target/debug/rustsearch --pair
```

The source process stops its writer and sends the frozen snapshot, the
pre-restore revision and three fixed synthetic changes. The peer validates
the changes against its own fixture, reconstructs the snapshot in a private
store and repeats the guarded recovery checks. It starts a bound publisher
on a fresh feed and verifies two new followers before and after restart.
After replay the peer avoids writes to keep the returned generation stable.

The peer sends the reconciled snapshot back while the publisher remains
online. The source machine starts a fresh follower, verifies the generation,
read-only role, all 1,001 candidate IDs and known version, then restarts
that follower and repeats the checks. The peer requires acknowledgement
of its generation and rechecks the writer before exiting. Both directions
use [offline transfer](transfer-rs2.md) and fresh backup stores. The two
file hashes identify different recovery points. They need not be equal.

### Trusted launcher

To repeat on two machines supply an executable wrapper as the final
argument. The wrapper receives no arguments. A launcher can also run
locally, so the output label alone establishes no host separation.

```sh
node benchmarks/restore-drill.mjs target/debug/rustsearch --pair /private/bin/launch-peer
```

For example, with a preconfigured SSH alias, pinned host key and private
unprivileged installation on a disposable test host, use this wrapper:

```sh
#!/bin/sh
exec ssh -T -o BatchMode=yes -o StrictHostKeyChecking=yes -o ForwardAgent=no \
  -o ClearAllForwardings=yes recovery-peer \
  'cd /opt/drill && exec node benchmarks/restore-drill.mjs ./rustsearch --peer'
```

Stage `benchmarks/restore-drill.mjs`, `benchmarks/restore-stream.mjs`,
`tools/backup-rs2.mjs`, `tools/transfer-rs2.mjs` and `tools/export-json.mjs`
with verified binaries. Keep stdin and stdout private and transparent.
No banners, PTYs, protocol logging or shell output may share this channel.
The [framing helper](../benchmarks/restore-stream.mjs) limits each JSON
frame to 1 MiB and waits up to 90 seconds per receive. The parent gives
the launcher 180 seconds. Enforce independent remote lifetime and resource
limits. The trusted transport must authenticate both sides. A manifest
sent alongside its data cannot do that. Keep all test catalogs disposable.

Success requires exit 0, two return-reader checks and zero unreconciled
changes. The parent measures `round_trip_ms` from before launching the peer
through its exit, excluding initial fixture creation. Other intervals use
each process's own monotonic clock. No wall-clock synchronization is needed.
The return transfer is a single copy. This drill does not exercise continuous
cross-host replication, quorum, failover election or power-loss durability.

### Two-host test on 16 December 2026

A macOS ARM64 debug CLI built at `1ac2a5f` generated the fixture. The
Linux x86-64 release CLI built at `8237b7a` ran under a temporary dynamic
user with a private network, 512 MiB tmpfs, 2 GiB memory limit and
150% CPU quota. SSH carried the verified tools, binaries and the
two snapshot transfers. The Linux publisher used `--publish-bound`.

The checkpoint contained 1,000 documents. Before replay the replacement,
deletion and insertion were all absent. After replay and restart there
were zero discrepancies across 1,001 distinct IDs, including the absent
deleted ID. Two Linux followers and one return follower on the Mac
were checked before and after restart. Each refused writes.

In this run the Linux restore step took 204.3 ms. The round trip took
78.46 seconds including launcher startup and delivery of the Linux
runtime. This sample measures the synthetic drill on temporary storage.
Actual recovery time and potential loss depend on the workload, retained
event log and backup interval. A missing event log would have left
all three post-checkpoint changes unrecovered.

## Restore onto an empty local write group (main only)

`node benchmarks/cluster-restore.mjs target/debug/rustsearch` runs on Unix
and starts only its own loopback processes with synthetic data.

1. A standalone writer fills two explicit indexes with 1,798 live
   documents, including a second revision, an external version 88 and two
   deletions. It publishes one rs2 snapshot, which the script freezes.
   Three later acknowledged writes stay outside it.
2. Offline `--restore` rebuilds a staging directory. A standalone reader
   serves it. Three members of a new [write group](cluster.md) start on
   empty directories.
3. The script copies through public requests only: the mapping of each
   index, then every document with its version as an external version in
   bulk requests to the leader.
4. Each member must hold exactly the frozen state: counts, sources and
   versions. The three later writes are absent. The script replays them
   with fresh revision guards, kills one member, restarts it and compares
   all members again.

One run of a debug build on a shared laptop on 19 December 2026 took
0.4 s for the offline restore, 1.6 s until the group had a leader and
2.8 s to copy and confirm 1,798 documents on three members. This is a
functional drill, not a capacity measurement.

The copy keeps sources and versions. It does not keep revision tokens or
the deletion history, and it needs the staging copy next to the group.
The group must be empty and must not take other writes during the copy.

5. The origin then changes 60 documents, adds 21 and deletes 10, and
   publishes a second snapshot. [Incremental restore](advance-rs2.md)
   writes these 91 differences to the group and leaves the three replayed
   writes alone. Every member must equal the second snapshot, with
   versions.

Remote storage, several hosts and large catalogs remain untested.
