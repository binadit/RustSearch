# Snapshots of indexes over HTTP

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main a standalone server, or the leader of a [write group](#in-a-write-group), can store named snapshots of whole indexes in a directory, or in an [S3 bucket](snapshots-s3.md), and restore them, with the request forms of OpenSearch. A later snapshot stores only files that are new. This is separate from the [snapshot feed](replication.md) and the offline [rs2 files](backup-rs2.md), which work on a whole catalog.

A snapshot holds every document in clear text. Give its directory the same protection as the data directory. A copy on the same disk does not survive the loss of that disk.

## Start the server

The operator names one existing directory. Repositories can only lie directly below it. For a bucket, alone or next to a directory, see [snapshots in S3](snapshots-s3.md).

```sh
mkdir -p /path/to/backups
rustsearch --data /path/to/data --backup-root /path/to/backups
```

The directory may not lie inside the data directory or contain it. `--backup-root` works with `--translog`, authentication and TLS. After 0.2.0-beta.3 it also works with [`--cluster`](#in-a-write-group). It excludes `--failover`, `--publish` and `--follow`. Without the option the server answers snapshot requests with HTTP 400 and lists an empty or earlier registration.

## Make, inspect and restore

Every request needs an admin token when authentication is on.

```sh
base=http://127.0.0.1:9200
json='Content-Type: application/json'
curl -fsS -X PUT "$base/_snapshot/daily" -H "$json" \
  -d '{"type":"fs","settings":{"location":"daily"}}'
curl -fsS -X PUT "$base/_snapshot/daily/monday?wait_for_completion=true" \
  -H "$json" -d '{"indices":"tickets"}'
curl -fsS "$base/_snapshot/daily/_all"
curl -fsS "$base/_snapshot/daily/monday/_status"
curl -fsS -X POST "$base/_snapshot/daily/monday/_restore?wait_for_completion=true" \
  -H "$json" -d '{"indices":"tickets","rename_pattern":"(.+)","rename_replacement":"$1-restored"}'
```

Compare counts and a few known documents of the restored index before you switch an [alias](aliases.md) to it. To restore on another server, register the same directory there. Only one server at a time can change a repository. A second one gets HTTP 503.

| Request | Result |
| --- | --- |
| `GET /_snapshot`, `GET /_snapshot/{repository}` | Registered repositories |
| `PUT` or `POST /_snapshot/{repository}` | Prepares or accepts a directory or a place in the bucket. One with other files is refused |
| `DELETE /_snapshot/{repository}` | Forgets the registration. All files stay |
| `POST /_snapshot/{repository}/_verify` | Reads all snapshot descriptions and their checksums |
| `POST /_snapshot/{repository}/_cleanup` | Deletes files that no snapshot uses, such as those of an interrupted run |
| `PUT` or `POST /_snapshot/{repository}/{snapshot}` | Creates a snapshot. A name is never overwritten |
| `GET /_snapshot/{repository}/{snapshot}` | One snapshot, or all with `_all` |
| `GET /_snapshot/{repository}/{snapshot}/_status` | Files and bytes, in total and newly stored |
| `GET /_snapshot/{repository}/{snapshot}/{index}/_status` | The same for one index. `stats.incremental` still covers the whole snapshot |
| `GET /_snapshot/_status`, `GET /_snapshot/{repository}/_status` | Snapshots that are being made at this moment, with the number of indexes that are done |
| `GET /_cat/repositories?format=json`, `GET /_cat/snapshots/{repository}?format=json` | The same lists as rows |
| `POST /_snapshot/{repository}/{snapshot}/_restore` | Restores all named indexes or none |
| `PUT /_snapshot/{repository}/{snapshot}/_clone/{target_snapshot}` | A second snapshot of the named indexes, without copying files |
| `DELETE /_snapshot/{repository}/{snapshot}` | Deletes it and the files that no other snapshot uses |

## In a write group

After 0.2.0-beta.3 a member of a [write group](cluster.md) accepts `--backup-root`. Only the leader makes a snapshot.

- A registration belongs to one member. Register the same directory on every member, so that the next leader can go on with it and stores new files only. Members on one host can share the directory, because only one at a time changes it.
- Send the request to the leader. Another member answers with HTTP 503 and type `cluster_not_leader`. Every member can list what the directory holds.
- Before the snapshot counts, a majority confirms the leader after the moment at which each index was taken. The snapshot therefore holds every write that was acknowledged before the request. Without that confirmation the answer is HTTP 503 with type `snapshot_exception` and no snapshot exists.
- That confirmation is a log entry which sets the [write block](block.md#in-a-write-group) to what it already is. Every member must run a version that knows the block.
- A group refuses `_restore`. [Fill a new group](#fill-a-new-group-from-a-snapshot) through a standalone server instead. Never put a restored directory in the place of a member's directory.

### Fill a new group from a snapshot

1. Start a standalone server on an empty directory with the same `--backup-root`, register the repository and restore the index.
2. Start the new members and a [router](shards.md) for them.
3. Name the standalone server in an old route file, such as `shard 0 127.0.0.1:19200`, and copy the index with the [copy tool](shards.md#change-the-number-of-shards). It needs a field mapped as `long` to page by.

   ```sh
   node tools/reshard.mjs restored.txt new-route.txt 19210 items n --block
   ```

4. Continue only after exit code 0. The tool compared the version and source of every document.

Versions are kept. Revisions, the versions of deleted documents and the write block are not: read a document again before a guarded write. Then replay from your source what was written after the snapshot.

## What is kept

- Documents with their IDs, versions and revisions, the mapping, the write block and the import marker of an index. Each index is taken at one moment between two writes. Several indexes in one snapshot are taken one after the other.
- Aliases, templates, pipelines, tokens and data streams are not part of a snapshot. With a data stream on the server you must name the indexes. A closed index cannot be part of a snapshot either.
- A write made after the snapshot is not in it. Replay later changes from your source.

## Checks and limits

- Files are stored under their SHA-256. A restore checks the hash and size of each file and the segment checksums, and opens the index before it becomes visible. A damaged file gives HTTP 500 with type `repository_exception` and restores nothing.
- `_verify` does not read the content of stored files. Rehearse a restore to test those.
- A snapshot exists once its description is written. An interrupted run leaves unused files, no half snapshot.
- A restore never replaces an index. The name must be free, also of closed indexes, aliases and streams. The limit of 32 open indexes applies.
- `indices` takes exact names or `*`. `rename_pattern` takes plain text around one `(.+)`, and `rename_replacement` may use `$1`. Options that would change the outcome, such as `partial` or `include_global_state` set to `true`, are refused.
- The work is finished when the reply arrives. `wait_for_completion` only selects the form of the reply. Another client can follow a running snapshot with `GET /_snapshot/_status`. The routes for running snapshots, one index and rows came after 0.2.0-beta.3.
- At most 16 repositories, and 256 snapshots in each. Types `fs` and, after 0.2.0-beta.3, [`s3`](snapshots-s3.md).

The [probe](../benchmarks/snapshots.mjs) runs in `check.sh` and passed on OpenSearch 3.9.0 on 25 December 2026. One difference it allows: equal files of two indexes are stored once here, so the new bytes of a first snapshot can be below its total. The server tests cover a restart, a second server, a changed stored file and a changed description. Power loss and a full disk were not tested.

`node benchmarks/cluster-snapshots.mjs target/debug/rustsearch` takes five snapshots from the leader of three local members during writes, then pauses a majority, pauses the leader until another one acknowledged a write, and kills the leader. It fills a new group of three from the last one, through a standalone server that still takes writes. Every snapshot that was reported as made is restored on a server outside the group and must hold every write acknowledged before it, with equal versions and revisions. All members ran on one host.
