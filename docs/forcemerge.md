# Merge segments (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

`POST /{index}/_forcemerge` rewrites one physical index, or every generation of one data stream, as a single segment without deleted rows. `POST /_forcemerge` does so for every index, one after another. Both need the admin grant.

```sh
curl -s -X POST 'http://127.0.0.1:19264/tickets/_forcemerge?max_num_segments=1'
```

```json
{"_shards":{"total":1,"successful":1,"failed":0}}
```

Use it once an index no longer changes, for example after a rollover or a large import. RustSearch merges in the background by itself, so an index that keeps receiving writes does not need it.

- Documents, `_version`, `_seq_no`, `_primary_term` and the version history of deleted IDs stay the same. An open point in time keeps its own view.
- Writes to an index wait while it is merged. Searches go on. Other changes to the set of indexes return 429 until the request ends.
- A started merge runs to its end, also when the client disconnects. The remaining indexes are then skipped.
- The old segments are removed after the new one is complete. Leave free disk space for a second copy of the index.
- An index that already has one segment without deleted rows is left alone.
- When a background merge replaces the same segments first, the request starts over. If that still happens after 20 seconds it returns 429 and nothing is lost. Repeat it later.
- A process that stops during a merge keeps the [previous segments](merge-crash.md).

## Differences from OpenSearch

- `max_num_segments=1` is the only option and also the default. OpenSearch without that option decides by itself whether to merge. Other values, `only_expunge_deletes`, `flush`, a body, aliases, lists and wildcards return 400.
- Read-only replicas return 403. Members of a [write group](cluster.md) refuse the request, because a long merge would hold up their log.

## Evidence

`core/tests/force_merge.rs` merges an index right after 24 separate commits, with background merges possibly still running, and compares all revisions before, after and after a reopen. `server/tests/forcemerge.rs` checks both routes, ten refusals and a restart. `node benchmarks/forcemerge.mjs PORT [SECOND_PORT]` checks the segments, documents and errors of a disposable index. It passed on main and on OpenSearch 3.9.0. One difference is expected: OpenSearch keeps recent deletions in the merged segment for copies that have to catch up, RustSearch removes them. Its expectations follow recorded answers of OpenSearch 3.9.0, but the probe itself has so far run on main only.
