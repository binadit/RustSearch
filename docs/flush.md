# Synchronize committed local index directories

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `POST /stock/_flush` to synchronize one physical index. A logical
stream name includes its live backing generations. `POST /_flush` visits
every physical index and every live stream generation once, including
empty indexes. GET works on both routes. A successful response for two
local indexes looks like this.

```json
{"_shards":{"total":2,"successful":2,"failed":0}}
```

Use a Unix writer and an admin token when CLI authentication is active.
Embedded applications enforcing grants must set `ScopedGrant` on non-admin
requests. Followers reject flush with HTTP 403. Non-Unix servers return
501. Send no body or URL options. HEAD, aliases, lists, wildcards,
`force`, `wait_if_ongoing` and synced flush are unsupported. Both compressed
and expanded request bodies are limited to 1 KiB.

## What success confirms

Each [document write](commit-durability.md) already waits for commit,
directory synchronization and reader reload. An explicit flush performs
another filesystem synchronization of committed directory entries. It
does not create a commit, increment a version, change deletion history,
reload a reader or publish a replica snapshot. RustSearch has no separate
transaction log to roll or truncate. For visibility use [refresh](refresh.md).

One worker pins catalog membership for up to 32 live readers. For each
entry it waits for the write lock, pins the active generation and asks the
Tantivy directory to sync under its writer lock. It also syncs the parent
directory containing CURRENT for a dynamic index, the stream root after
its generations and the catalog root last. It holds only one entry writer
at a time. Index writes can resume after that entry's turn. A concurrent
catalog change or another flush can cause HTTP 429.

This is a sequence of local directory syncs. There is no common commit
instant across indexes. The operation does not wait for background merges
to finish or check file integrity. It cannot certify power-loss safety,
remote storage, device caches or changes published after each sync.
Cancellation is checked between entries. Waiting for an existing writer
or an operating-system sync can delay cancellation.

## Failures

A failure returns an error without a successful shard count. Earlier
entries may already have synced.

- HTTP 500 `publication_uncertain` means a pending [directory publication](publication.md)
  remains unresolved. Flush never retries or clears its confirmation.
- HTTP 500 `writer_unavailable` means the writer is disabled or unavailable.
  Check storage health, reopen the index and reconcile affected IDs and
  revisions before replaying any write.
- HTTP 500 `flush_failed` means a requested directory sync failed. Investigate
  the filesystem before trying again. A later successful flush cannot
  establish whether an earlier write took effect.
- A reserved, unavailable stream prevents a complete global result.

## Verification

Run `node benchmarks/flush.mjs RUST_PORT OPENSEARCH_PORT` only on idle,
disposable loopback servers. Global flush touches every index on each
server. The probe creates its own temporary fixtures, verifies both
methods, stable document revisions, alias exclusion and stream rollover,
then retires the stream and removes the remaining fixtures. RustSearch
keeps retired stream data offline in the disposable directory.

Run `cargo test --locked -p rustsearch-core --lib durability` for injected
commit and flush failures. Run `cargo test --locked -p rustsearch-server
--lib --test flush` for publication failures, concurrent mapping changes,
restart and follower behavior.
