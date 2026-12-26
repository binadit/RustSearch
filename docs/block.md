# Block writes and clone an index (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

A write block freezes the documents of one index, for example while you copy or compare it. Reading goes on.

```sh
base=http://127.0.0.1:19264
curl -fsS -X PUT "$base/tickets/_block/write"
curl -fsS -X POST "$base/tickets/_clone/tickets-before-cleanup"
curl -fsS -X PUT "$base/tickets/_settings" -H 'Content-Type: application/json' \
  -d '{"index.blocks.write": false}'
```

All these requests need admin access.

## Block

- `PUT /{index}/_block/write` sets the block. `PUT /{index}/_settings` with `index.blocks.write` sets it with `true` and removes it with `false` or `null`. The setting may be nested, start with `blocks` or stand under `settings`. No other setting can change.
- After 0.2.0-beta.3 `PUT /_settings` with the same body sets or removes the block of every index, one after the other in order of name. After an error the first ones can have changed. An index made meanwhile is not included.
- Once the reply arrives, no earlier write is still running and no later one is accepted.
- Every request that creates, changes or deletes documents returns HTTP 403 with type `cluster_block_exception`. A bulk request returns HTTP 200 with that error for each action on the index, and its actions on other indexes go on.
- Searching, `_refresh`, `_flush`, `_forcemerge`, added mapping fields, aliases and removal of the index still work.
- The block is a file in the index directory and survives a restart. `GET /{index}/_settings` shows it as `"blocks": {"write": "true"}`. When it is off, nothing is shown.
- When storing the block fails with HTTP 500, writes stay refused. Set or remove the block again.

A block is not an access rule: any administrator can remove it. Version `0.2.0-beta.2` and older do not know the file and accept writes.

## In a write group

The leader of a [write group](cluster.md) accepts the block and its removal. The change goes through the group's log, so every member has it after the same writes. The next leader keeps it, and so does a member that adopts the group's state. After HTTP 500 with type `publication_uncertain` read `GET /{index}/_settings` on the leader before you decide.

Upgrade every member before the first block. An older member does not know this log entry and stops applying the log.

## Clone

`POST` or `PUT /{index}/_clone/{target}` copies a blocked index to a new name on the same server.

- The copy has the same mapping, documents, versions, revisions and recent deletions. A revision read from the source therefore also guards a write to the copy. A copy made with `POST /_reindex` starts with new revisions and needs no block.
- The copy keeps the block, as in OpenSearch. Send `{"settings": {"index.blocks.write": null}}` for a copy that accepts writes at once. Other settings and aliases in the body return 400.
- Without a block on the source the request returns 400 with type `illegal_state_exception`. An existing target returns 400 as well.
- The new index appears only when it is complete. An interrupted copy leaves no index.
- At most 100,000 documents and 256 MiB of sources. The copy is a full copy on disk, not a set of links. Check the free space.

## Limits

Only one exact physical index at a time, without aliases, streams, patterns or URL options. No `read`, `read_only` or `metadata` block and no `_shrink` or `_split`. A follower and a [shard router](shards.md) refuse both, and a [write group](cluster.md) refuses the clone. Snapshots do not contain the block.

## Check

`node benchmarks/block.mjs PORT` sends seven kinds of writes and four bulk actions to a blocked index, compares two clones with their source by document, version and revision, and removes the block in three ways. `server/tests/block.rs` adds restarts, an index with an inferred mapping, and four concurrent writers: in five rounds no write landed after the block was confirmed. `node benchmarks/cluster-block.mjs BINARY` races writers with a block on three members and checks it through a change of leader, a state transfer and a restart of the whole group. `block.mjs` passed on RustSearch and OpenSearch 3.9.0 on 25 December 2026. Two answers differ. Cloning an index without a block gives 400 here and 500 on OpenSearch. A delete or update by query on a blocked index gives 403 on both, but OpenSearch lists the documents in `failures` and RustSearch returns one error.
