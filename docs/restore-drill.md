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
