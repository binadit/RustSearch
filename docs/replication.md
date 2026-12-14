# Local replication and snapshot recovery

This preview supports one publishing process and read-only followers on a trusted local filesystem. Each process runs its own search index. This is asynchronous snapshot replication. It does not elect a leader, distribute shards, transfer data over HTTP or provide quorum durability.

## Run two nodes

In a fresh private directory, start the publisher. Use different paths for the data, the shared feed and each follower. Restrict access to all these directories. The snapshot contains every original document in clear text, including data inaccessible to individual API tokens.

```sh
umask 077
mkdir -p "$HOME/.local/share/rustsearch/cluster"
cd "$HOME/.local/share/rustsearch/cluster"
rustsearch --data primary --publish feed --bind 127.0.0.1:19264
```

In a second terminal, start a follower once the first snapshot exists.

```sh
cd "$HOME/.local/share/rustsearch/cluster"
rustsearch --data reader --follow feed --bind 127.0.0.1:19265
```

Use a dedicated empty reader directory. Configure `--auth-file` separately on each process if required. The follower rejects writes even from an admin. For each node query `GET /_rustsearch/replication`. The roles are primary, replica or standalone. For a publishing pair compare the generation IDs and check both error flags.

```sh
curl -fsS -X PUT http://127.0.0.1:19264/books/_doc/1 -d '{"title":"An atlas"}'
curl -fsS http://127.0.0.1:19264/_rustsearch/replication
curl -fsS http://127.0.0.1:19265/_rustsearch/replication
curl -fsS http://127.0.0.1:19265/books/_source/1
```

A write can succeed before it reaches the feed. Poll for the document you wrote before relying on a follower. Equal generation IDs alone do not prove that the primary is alive or that recent changes were exported.

## Behavior during failure

- The publisher takes an exclusive writer lock on the feed. Use a new dedicated feed for each dataset. Never reuse an existing feed with a different primary. A publisher replaces the feed snapshot on startup.
- A background thread polls for changes at one-second intervals. Each changed generation requires a full export and reader rebuild. Budget disk space for both generations plus the feed. A snapshot is consistent per index. Separate indexes can reflect different instants.
- The follower verifies record structure and CRC32 before switching its local indexes together. CRC32 detects accidental damage. Only read trusted files. A corrupt new snapshot leaves the running follower on its last good generation and triggers retries.
- If the publisher stops, a running follower may keep returning stale data. A follower restarting from scratch needs a valid snapshot. There is no automatic failover. Never start multiple writers against the same dataset.

## Restore to a new primary

Quiesce writes and verify final records have reached the follower. Keep an independent copy of the authoritative input and any subsequent operations. From the cluster directory copy the complete snapshot to a new location while the feed is intact.

```sh
mkdir -m 700 backup-01
cp feed/current.rsnap backup-01/books.rsnap
rustsearch --data recovered-01 --restore backup-01/books.rsnap
rustsearch --data recovered-01 --bind 127.0.0.1:19266
```

The destination must not exist. Recovery validates the snapshot, rebuilds indexes in a temporary directory, checks that they reopen and then moves them into place. It preserves dynamic and explicit mapping modes. Verify counts, document IDs, field types and searches. Replay any missing writes before switching traffic. Keep the old data and server binary for rollback. To resume replication, stop the old publisher and use a new feed directory for the recovered instance.

Run `bash benchmarks/replication.sh /path/to/rustsearch` for the local failure and restore test.
