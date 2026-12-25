# Snapshots of indexes over HTTP

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main a standalone server can store named snapshots of whole indexes in a directory and restore them, with the request forms of OpenSearch. A later snapshot stores only files that are new. This is separate from the [snapshot feed](replication.md) and the offline [rs2 files](backup-rs2.md), which work on a whole catalog.

A snapshot holds every document in clear text. Give its directory the same protection as the data directory. A copy on the same disk does not survive the loss of that disk.

## Start the server

The operator names one existing directory. Repositories can only lie directly below it.

```sh
mkdir -p /path/to/backups
rustsearch --data /path/to/data --backup-root /path/to/backups
```

The directory may not lie inside the data directory or contain it. `--backup-root` works with `--translog`, authentication and TLS. It excludes `--cluster`, `--failover`, `--publish` and `--follow`. Without the option the server answers snapshot requests with HTTP 400 and lists an empty or earlier registration.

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
| `PUT` or `POST /_snapshot/{repository}` | Prepares or accepts a directory. One with other files is refused |
| `DELETE /_snapshot/{repository}` | Forgets the registration. All files stay |
| `POST /_snapshot/{repository}/_verify` | Reads all snapshot descriptions and their checksums |
| `POST /_snapshot/{repository}/_cleanup` | Deletes files that no snapshot uses, such as those of an interrupted run |
| `PUT` or `POST /_snapshot/{repository}/{snapshot}` | Creates a snapshot. A name is never overwritten |
| `GET /_snapshot/{repository}/{snapshot}` | One snapshot, or all with `_all` |
| `GET /_snapshot/{repository}/{snapshot}/_status` | Files and bytes, in total and newly stored |
| `POST /_snapshot/{repository}/{snapshot}/_restore` | Restores all named indexes or none |
| `PUT /_snapshot/{repository}/{snapshot}/_clone/{target_snapshot}` | A second snapshot of the named indexes, without copying files |
| `DELETE /_snapshot/{repository}/{snapshot}` | Deletes it and the files that no other snapshot uses |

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
- The work is finished when the reply arrives. `wait_for_completion` only selects the form of the reply. There is no route that lists running snapshots.
- At most 16 repositories, and 256 snapshots in each. Only type `fs`. Remote storage such as S3 is not supported.

The [probe](../benchmarks/snapshots.mjs) runs in `check.sh` and passed on OpenSearch 3.9.0 on 25 December 2026. One difference it allows: equal files of two indexes are stored once here, so the new bytes of a first snapshot can be below its total. The server tests cover a restart, a second server, a changed stored file and a changed description. Power loss and a full disk were not tested.
