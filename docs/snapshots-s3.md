# Snapshots in an S3 bucket

RustSearch is designed as an alternative to OpenSearch for local full-text search.

After 0.2.0-beta.3 a [snapshot repository](snapshots.md) can lie in a bucket of an S3-compatible store. All snapshot requests work as with a directory: later snapshots send only new files, and an empty server can restore from the bucket.

**Not yet tested against a real store.** Every test so far uses a small S3 imitation inside the test process. Request signatures match three examples from the S3 documentation. AWS S3, MinIO and other stores remain untested. Rehearse a snapshot and a restore on your own store before you rely on this.

A snapshot holds every document in clear text. Keep the bucket private and turn on encryption at rest in the store. RustSearch does not encrypt files itself.

## Start the server

Write the place in a private file and pass the keys in the environment, or put them in the same file.

```sh
umask 077
cat > /path/to/s3.json <<'JSON'
{
  "endpoint": "https://s3.eu-central-1.amazonaws.com",
  "region": "eu-central-1",
  "bucket": "my-backups",
  "prefix": "search/server-1",
  "ca": "/etc/ssl/cert.pem"
}
JSON
export AWS_ACCESS_KEY_ID=... AWS_SECRET_ACCESS_KEY=...
rustsearch --data /path/to/data --backup-s3 /path/to/s3.json
```

| Field | Meaning |
| --- | --- |
| `endpoint` | `https://host` with an optional port. Plain `http` is accepted for this machine only |
| `region`, `bucket` | Required. The bucket must exist. It is addressed in the path, not in the host name |
| `prefix` | Optional. Every repository lies below it |
| `ca` | PEM file with the authorities to trust, required for `https`. A relative path starts at the directory of the S3 file. macOS has a list in `/etc/ssl/cert.pem`, many Linux systems in `/etc/ssl/certs/ca-certificates.crt` |
| `access_key_id`, `secret_access_key`, `session_token` | Optional. Without both keys the server takes `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` and `AWS_SESSION_TOKEN` from its environment |

- The file must have mode 0600. Never commit it. The server never prints keys, and an error shows only the status and error code of the store.
- The file is read again for every request, so new keys in it need no restart. Keys in the environment do. A snapshot under way keeps the keys it started with, so temporary keys must outlive it.
- `--backup-s3` works next to `--backup-root` and in the same modes, including the leader of a [write group](snapshots.md#in-a-write-group). Unix only.
- The keys need the rights to list the bucket and its multipart uploads, and to read, write and delete objects and abort uploads below the prefix. To restore, rights to list and read are enough.

## Register, back up and restore

```sh
base=http://127.0.0.1:9200
json='Content-Type: application/json'
curl -fsS -X PUT "$base/_snapshot/offsite" -H "$json" \
  -d '{"type":"s3","settings":{"bucket":"my-backups","base_path":"daily"}}'
curl -fsS -X PUT "$base/_snapshot/offsite/monday?wait_for_completion=true" \
  -H "$json" -d '{"indices":"tickets"}'
```

`bucket` must be the one in the file. `base_path` is one plain name. Other settings are refused.

After the loss of a server, start a new one on an empty directory with the same place in its file, register the repository and restore:

```sh
curl -fsS -X POST "$base/_snapshot/offsite/monday/_restore?wait_for_completion=true"
```

Then replay from your source what was written after the snapshot.

## What happens on failures

- A request that gets no answer, or an answer such as 429 or 503, is tried up to six times with growing pauses. An attempt ends after 30 seconds without progress and after about five minutes at most, or two minutes when it only reads. Redirects are not followed.
- Files above 8 MiB travel in parts. A lost connection repeats one part. A file appears in the bucket only when it is complete.
- A snapshot exists once its description is stored, after all its files. When a snapshot fails, make it again: files that arrived are not sent again. If the store never answered the last request, list the snapshots first, because that one can exist.
- When an upload fails for good, the server ends it. If that fails too, its parts stay and cost space. `_cleanup` ends the uploads that the store lists. Some stores do not list them by prefix, so also set a lifecycle rule that aborts incomplete uploads.
- A restore checks the size and SHA-256 of every file, as with a directory, and publishes all indexes or none.

## One server at a time

- A server that changes a repository claims the object `lock.json` in it and renews that claim. Another server gets HTTP 503 meanwhile. The object stays, marked as free. Never delete it. Reading and restoring need no lock, so do not delete a snapshot that is being restored.
- After a crash the claim stays. It also stays, even after a success, when the store once gave no clear answer to a removal or to the last request of a snapshot, because that attempt could still take effect. A next change then gets HTTP 503, so try it again later. Ten minutes after its last renewal, by the clock of the store, the next request takes it over.
- A server proves its claim before every change, also after the machine slept. If another one took over, for example during more than ten minutes of local work on one file, it stops without a snapshot. A store that carries out a request more than ten minutes late could still break this rule.
- This needs a store with conditional writes (`If-None-Match` and `If-Match` on `PUT`) and lists that are always up to date. Registering a new repository tests the conditions and refuses a store that ignores them. By their source code, MinIO versions from at least December 2024 to April 2025 ignore `If-Match` on a missing object. Those are refused.

## Limits

- Files are sent one after the other, with a new connection per request. One index file can hold at most 625 GiB.
- At most four requests work with the bucket at the same time, including reads. More get HTTP 429. During a restore no other index can be created.
- Stopping the server waits for requests to the store that are under way.
- An older version refuses to start while a repository of type `s3` is registered. Remove the registration first. That keeps all objects.
- In a bucket with versions, deleted files stay as old versions until a lifecycle rule removes them.
- No proxies, no keys from cloud metadata services, no storage classes and no IPv6 address as endpoint.

The tests are in `server/tests/snapshots_s3.rs` and `server/src/backup/remote/tests.rs`. They cover signatures, parts, lost answers, refusals, interrupted uploads and restores, changed objects, the lock, HTTPS with a wrong authority, a write group of one member and a restore on an empty server with read-only keys.
