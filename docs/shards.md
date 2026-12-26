# Spread an index over several write groups (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

`--route FILE` starts a router. Behind it stand several [local write groups](cluster.md). Each group holds one shard of every index. The router sends a document to the shard that its ID names and merges searches, counts and reads of known IDs from all shards.

This is an experimental building block for loopback tests. The number of shards is fixed when the first document is written. A change takes a copy while writes are stopped. There is no online rebalancing and no test across hosts. Do not use it for data you cannot rebuild.

## Start a router

Start every shard as its own write group, with its own `group` value and `secret`. Then name the HTTP addresses of the members per shard in a route file.

```text
# shard NUMBER ADDRESS...
shard 0 127.0.0.1:19201 127.0.0.1:19202 127.0.0.1:19203
shard 1 127.0.0.1:19211 127.0.0.1:19212 127.0.0.1:19213
```

```sh
rustsearch --route route.txt --bind 127.0.0.1:19200
```

- A file names 1 to 64 shards, numbered from 0 without gaps, each with 1 to 7 members.
- Every address is a distinct loopback address with a fixed port.
- `--route` takes only `--bind`, `--tls-cert` and `--tls-key`. A router has no data directory and no auth file.
- The file is read once at start. Restart the router after a member was [replaced](cluster.md#replace-a-lost-member).
- A line `remote NAME ADDRESS...` names [another cluster](#search-other-clusters) for searches and counts.
- A line `tls-ca FILE` makes the router use [HTTPS to all members](tls.md#a-write-group-and-its-router).
- Several routers can serve the same shards. They share nothing.

The router keeps no documents, no credentials and no log. It passes the caller's `Authorization` header to the members, and the members decide. Give every member of every shard the same auth file. `GET /` and `GET /healthz` on the router answer without a token and name only the number of shards and members.

## Where a document goes

The shard of an ID is the MurmurHash3 value of 32 bits with seed 0 over the UTF-16 little-endian code units of the ID, read as a signed number, modulo the number of shards and never negative.

Changing the number of shards changes where existing IDs belong. The router does not detect that. [Copy the index](#change-the-number-of-shards) to a new set of groups instead.

A write without an ID (`POST /{index}/_doc`) receives its ID from the router, which then creates the document on the shard of that ID. The `routing` parameter is not interpreted. A member refuses it.

## Routes

| Request | What the router does |
| --- | --- |
| `PUT /{index}` and `DELETE /{index}` | Sends the request to every shard. |
| `GET` and `HEAD /{index}`, `GET /{index}/_mapping` | Asks shard 0. |
| `/{index}/_doc/{id}`, `_create/{id}`, `_update/{id}`, `_source/{id}` | Passes the request with its URL options to the shard of the ID and returns that answer unchanged. |
| `POST /{index}/_doc` | Chooses an ID, then as above. |
| `POST /{index}/_bulk` | Splits the actions by shard, keeps their order per shard and returns the items in request order. Every action needs an `_id`. |
| `POST /{index}/_search` | Accepts `query`, `size`, `from`, `sort`, `search_after`, `_source` and some [aggregations](#merged-aggregations). Asks every shard for its first `from + size` hits and merges them. |
| `POST /{index}/_count` | Accepts `query`. Adds the counts. |
| `POST /{index}/_mget` | Accepts `ids`. Asks each shard for its own IDs and answers in request order. |
| `POST /{index}/_search/point_in_time`, `POST /_search`, `DELETE /_search/point_in_time` | See [point in time](#point-in-time). |
| `POST /{index}/_search?scroll=30s`, `/_search/scroll` | See [scroll](#scroll). |
| `POST /{index}/_refresh` | Sends the request to every shard. |
| `POST /{index}/_delete_by_query` | Sends the request to every shard and adds the results. `max_docs` is refused, because it would count per shard, and so is `wait_for_completion=false`. |
| `POST /{index}/_update_by_query` | As above. One shard can refuse a [script](update-by-query.md#script) that another applied. |

Every other route answers 404 or 400 on the router. That includes multi-search, explain, aliases, templates and all global routes. Ask a member of one shard directly when a per-shard answer is what you need, and never read a router's refusal as an empty result.

Request bodies are limited to 8 MiB. A request with `Content-Encoding` is refused with 415.

## Merged searches

- With a sort, hits are ordered by the first sort key and then by ascending `_id`, as on one server. Documents without a value come last in both directions. Members return the value they sorted by in `sort` for long, double, keyword and date fields, a date as milliseconds since 1970.
- [`search_after`](search-after.md) works as on one server: one long field and `_id` ascending, with `from` at zero. A cursor passes the window of 10000 hits. Writes between pages can appear in a later page.
- Without a sort, hits are ordered by descending `_score` and then by ascending `_id`. Every shard scores with its own term statistics, so the order can differ from one unsharded index. The set of matching documents does not.
- `hits.total` is the sum of the exact totals. `from + size` is at most 10000.
- An answer is complete or it is an error. When one shard refuses or cannot be reached, the router returns no partial hits.

## Merged aggregations

The router merges `terms`, `range`, `date_range`, `histogram`, `date_histogram`, `min`, `max`, `sum`, `avg`, `stats`, `value_count` and `cardinality`, and `filter`, `filters`, `missing`, `terms`, `range`, `date_range` and histograms with these metrics as children. The answer is the one a single index gives, not an estimate:

- For `terms` the router asks every shard for up to 10000 buckets, adds the counts and then applies `size`. A shard with more than 10000 different terms makes the request fail with 400. Narrow the query instead.
- [Metrics per group](bucket-metrics.md) are added per key before the router applies `order` and `size`, so a group that is small on every shard is not lost. Upgrade members before routers.
- `cardinality` is exact as well, over all matches and in every bucket. A value can occur on several shards, so the shards return the values and the router counts every value once. Each shard may return up to 16 MiB of bucket keys and values. A larger answer fails with 400. Members older than this feature refuse the request, so upgrade members before routers.
- For `avg` it asks the shards for the sum and the count.
- The `min_doc_count` of a histogram applies to the added counts. Without it, or with 0, the answer includes the empty buckets, also those between the ranges of two shards. As on one index, such a histogram may span at most 1024 buckets over all shards together.
- The [calculations over bucket counts](bucket-pipeline.md) run in the router after the counts are added: `sum_bucket`, `avg_bucket`, `stats_bucket`, `min_bucket` and `max_bucket` next to a histogram, `cumulative_sum` and `derivative` inside a numeric one. The shards never see them.
- A [composite](composite.md) page holds the first keys behind the cursor over all shards, each with its full count. Pass `after_key` on as on one index. Every page reads the shards anew, so keep the index stationary while you page.
- A [nested](nested-aggregation.md) aggregation adds the objects of all shards, and its terms as well. A shard with more than 1000 different nested terms makes the request fail with 400. One index alone allows 10000.
- A request has at most 16 aggregations, and at most 16 child metrics in all buckets together, as on one index.
- An `avg` or `stats` of long values whose sum does not fit in 64 bits is refused with 400, where `avg` on one index still answers.
- Sums of long values are exact. Sums of double values are added per shard first, so the last digits can differ from one index.

Deeper buckets are refused with 400. A member's own limits, such as 100000 matches for aggregations, apply per shard.

## Which member answers

A router asks the members of a shard in turn, starting with the one that last answered a write. A member that is not the leader refuses a write without applying it, and the router asks the next one for up to ten seconds.

Any member answers a read. A read through the router can therefore miss a write that was acknowledged a moment earlier, as on a [member of a group](cluster.md#what-a-group-accepts). After a write through the same router the leader is asked first.

## Change the number of shards

[tools/reshard.mjs](../tools/reshard.mjs) copies one index from the shards of one route file to those of another. It needs Node.js 22.13 or newer.

After 0.2.0-beta.3 the old side can also be one standalone server: write its address as the only member of `shard 0` in the old route file. No router runs with that file. This moves an index from a standalone server, or from a [restored snapshot](snapshots.md#fill-a-new-group-from-a-snapshot), into one or more write groups.

1. Start the new write groups and a router for them, with a new route file. No member may be in both files.
2. Stop all writes to the index, through every router and directly. With `--block` in step 3 the tool does this itself: it sets a [write block](block.md) on every old shard before it copies. With `--live` clients keep writing and the tool [blocks only at the end](#copy-while-clients-write).
3. Run the copy. Put an admin token in `RUSTSEARCH_TOKEN` when authentication is on.

   ```sh
   node tools/reshard.mjs old-route.txt new-route.txt 19210 items n --block
   ```

   `19210` is the port of the new router, `items` the index and `n` a field mapped as `long`. The tool pages by that field and the ID. Documents without a value are included.
4. Send clients to the new router only after exit code 0. Keep the old groups until you accepted the result.

The tool creates the index with the same mapping and writes every document with its version. Afterwards it reads the source again, compares each source and version with the new shard where the document belongs, and requires equal totals. It prints one JSON line with the number of documents per new shard.

With `--block` clients get HTTP 403 for writes from the moment the copy starts, and every write acknowledged before is in the copy. The old shards stay blocked afterwards, also when the tool fails. To return to them, send `PUT /{index}/_settings` with `{"index.blocks.write": false}` to the leader of each old shard. Every old member must run a version that knows the block.

After an interruption run the same command again. Documents that arrived are recognized by their version. A finished copy can be checked the same way.

Exit code 1 means that the copy is not accepted. The message names the reason without IDs or contents. When a copied document differs or the totals differ, start again with new empty shards. The tool deletes nothing.

`_seq_no` and `_primary_term` are new after the copy, so clients must read a document again before a guarded write. The versions of deleted documents are not copied. An index without a `long` field cannot be copied this way.

### Copy while clients write

```sh
node tools/reshard.mjs old-route.txt new-route.txt 19210 items n --live
```

1. The tool copies all documents in passes and compares each with its new shard. A later pass takes only documents whose `_seq_no` changed since.
2. When a pass finds little left, or no longer gets ahead of the writers, it blocks every old shard, exactly as `--block` does.
3. It copies what changed in the meantime, removes what was deleted and requires equal totals. Then it exits with code 0 and the clients can move to the new router.

Clients get HTTP 403 for writes only from step 2. The result reports `while_blocked` with the number of documents written and removed then, and the milliseconds from the first block to the end. That time still grows with the index, because the tool lists every ID once more. A document that was deleted and created again during the copy can add about a minute: the new shard refuses its lower version until it forgets the delete.

The tool removes only documents that it wrote in the same run. If the new shards hold a document that the old ones lack, it stops before the block. After an interruption that happens when a document was deleted in between. Start again with new empty shards.

In one run on a busy Apple laptop, with a release build, 100,000 documents of 20 words, two old and three new shards of one member each and one client that kept writing, writes were refused for 133 seconds with `--block` and for 3.7 seconds with `--live`. The whole copy took 133 and 174 seconds. `node benchmarks/reshard.mjs BINARY` checks the outcome with three writers that add, change, delete and re-create documents, and `--reborn` adds documents whose versions started over.

It keeps every ID in memory. All documents need a revision. The old members must run a version of main from 25 December 2026 or later, which can return it in a search.

## Rescue an index from a group without a majority

A group that lost most of its members for good elects no leader and accepts no writes. Its remaining members still answer reads. Add `--without-majority` to copy from them into new groups:

```sh
node tools/reshard.mjs old-route.txt new-route.txt 19210 items n --without-majority
```

The two route files may name the same number of shards. Where a shard has a leader the tool uses it. Otherwise it reads the reachable member that applied the most entries.

**This can lose acknowledged writes.** An acknowledged write is on a majority, and the members that held it may be the ones that are gone. The comparison after the copy proves only that the new shards equal the member that was read. The result lists `applied` and `logged` per rescued shard. A higher `logged` means that the member stored entries that it never applied and that are not in the copy. Compare with your own source of the data.

Use it only when the missing members cannot return. Stop what is left of them first, because a majority that is merely unreachable can still accept writes. When a majority can return, start those members instead.

## Failures

| Answer | Meaning |
| --- | --- |
| 503 `shard_unavailable` | No member of a shard accepted the request. It was not applied on that shard. |
| 504 `shard_outcome_unknown` | A member received a write and did not answer in time. Read the affected documents before any retry. |
| 502 `shards_disagree` | Shards gave different answers to one request for all of them, with `shard_statuses` and the error types in `shard_errors`, both in shard order. Part of it may be applied. |
| 500 `publication_uncertain` | Passed on from a member. See [the write group](cluster.md#failures). |

- A bulk request answers 200 with one item per action. The items of a shard that failed carry status 503 or 504 and one of the error types above. Items of other shards are applied. Check `errors` and every item.
- `PUT /{index}` on a set of shards where some already hold the index creates it on the others and compares the mappings of all shards. Equal mappings answer 200, so that a repeat finishes a partial creation. Different mappings answer 502 `shards_disagree`: delete the index through the router and create it again. A repeated `DELETE /{index}` finishes a partial removal in the same way.
- A write is one shard's write. There is no transaction across shards: a bulk request, a delete by query or an update by query can succeed on one shard and fail on another. After any answer but 200 to an update by query, read the documents before you repeat an increment.
- The router never repeats a write that a member received.

## Search other clusters

A route file can name up to 16 other clusters, each with 1 to 7 addresses: its router, one server or the members of one write group.

```text
shard 0 127.0.0.1:19201
shard 1 127.0.0.1:19211
remote eu 127.0.0.1:19300
```

`POST /items,eu:items/_search` then searches the `items` index of this router and that of `eu` in one request. `_count` takes the same names.

- Name 1 to 16 indexes, each as `INDEX` for the shards of this router or `NAME:INDEX` for a remote. Patterns and repeated names return 400. An unknown remote returns 404 `no_such_remote_cluster_exception`.
- Hits of a remote carry its name in `_index`, such as `eu:items`. An answer that involved a remote has `_clusters` with the number of clusters.
- Merging works as for [shards](#merged-searches). Two clusters can hold the same ID. Both hits are returned, in the order of `_index` when the rest is equal.
- `search_after` needs a request for one index, because a cursor of a value and an ID would pass over an equal ID in another cluster. Use `from` and `size` up to 10000 hits otherwise.
- [Aggregations](#merged-aggregations) work as over shards, with one exception: a `cardinality` needs the values themselves. A remote that is one server or group gives them, a remote router refuses with 400.
- **The router sends the caller's `Authorization` header to every remote that the request names.** Name only clusters that may see those tokens. Each cluster checks the token against its own grants, and nothing is shared between them.
- The answer is complete or it is an error. A missing index, a refused token or another refusal by a remote is passed on with the name of the remote in `error.cluster`. A remote without a complete answer gives 503 `remote_cluster_unavailable`. There is no `skip_unavailable`.
- Only `_search` without URL options and `_count` reach a remote. Documents, bulk requests, scroll, point in time and index changes return 400 for these names.
- A `tls-ca` line applies to the remotes as well.

`node benchmarks/remote-search.mjs target/debug/rustsearch` starts three clusters on loopback and compares 30 sorted pages, 5 counts and 6 aggregations with one server that holds the same documents. It also covers equal IDs, refused names, different grants per cluster, a stopped remote and certificates of another authority. It has not run between hosts and has not been compared with OpenSearch.

## Point in time

A [point in time](pit.md) over all shards has the same requests, options and limits as on one server. The limits count per shard.

- Every shard freezes its own view, on the member that answers. The views are taken at almost the same moment, not at one shared moment. A write during the opening can be in the view of one shard while a later write to another shard is missing. Stop writes while you open when that matters.
- A member that is behind freezes what it holds, as for an ordinary search. Refresh through the router first when you need the last writes.
- The `pit_id` names one member per shard and the ID that member gave. The router keeps nothing, so another router on the same route file accepts it too. Treat it as private.
- When one shard refuses, the router closes what the others opened and returns that refusal. What it cannot close ends with its keep-alive.
- When the member that holds a part stops, the answer is 503. After its restart the answer is 404. Open a new point in time and start again from the first page.
- 429 means that a member already holds two views of this index or eight in all.

## Scroll

A [scroll](scroll.md) over all shards takes the same requests as on one server and reads a point in time over the shards. Three things differ:

- The `_scroll_id` is longer. It holds the views, the sort, the page size and the key and ID of the last hit in readable form. Treat it as private and send it in a request body only.
- An ID is not used up. The same ID gives the same page again, so a lost answer can be asked for once more.
- The scroll ends 60 seconds after its start. The `scroll` value is checked, but it neither shortens nor extends that. Clear the scroll when you are done, because it takes one of the two places per index on a member.

## Limits

- The number of shards is fixed. A change needs a full copy into new groups and a short stop of the writes at its end. There is no split in place, no move of a live shard and no automatic rebalancing.
- Shards are loopback write groups. The router speaks to loopback addresses only.
- After creation the router does not check that all shards still hold the same mapping. Create and change indexes only through the router.
- The router discovers neither members nor leaders by itself. It learns the leader of a shard from the first write.
- No scores from shared statistics, custom routing or cross-shard transactions.
- The hash was written from the published algorithm and checked against its published test values. Placement was not compared with a running OpenSearch.

## Evidence

Unit tests check the hash against published values of MurmurHash3, the spread of 20000 IDs over 1 to 64 shards, refused route files, the order of sort values and the merging of aggregations, including exact long sums, shards without values, values that occur on several shards, empty buckets between two shards, pages of keys, nested objects and every refused form.

`node benchmarks/shards.mjs target/debug/rustsearch` starts two shards of three members, one router and one unsharded server on fresh loopback data. Every member runs with the same `--auth-file`. It writes the same documents to both sides through single-document routes, generated IDs, updates, upserts, guarded writes, deletes and a bulk request of 300 actions. It then requires:

- every member holds exactly the IDs that an independent implementation of the rule assigns to its shard, with equal revisions inside a shard,
- sorted pages over long, double, keyword and date fields, cursors over a long field with equal and missing values, counts, reads of known IDs and aggregations equal the unsharded server, including IDs with spaces, slashes, non-ASCII letters and URL characters,
- scored searches return the same set of documents in descending score order,
- a point in time over both shards returns, in pages of 41 and 150, the documents and order of its opening while documents are added, changed and removed. A full shard leaves nothing open on the other one, and a stopped holder gives 503 and then 404,
- a missing token, a reader's write and a reader's search get the member's answer through the router,
- with four concurrent writers, a killed leader in one shard and a lost majority in the other: every acknowledged write is on the shard of its ID with the revision that was answered, every refused write is absent and the other shard keeps accepting writes,
- a creation or removal that reached one shard is finished by a repeat, and a shard with another mapping is reported,
- with no member of a shard left, searches, counts and reads of its IDs answer 503 instead of a partial result.

Deliberate defects in a scratch build made the probe fail, among them a hash over UTF-8 bytes, a missing tie-break, a shard page of `size` instead of `from + size`, totals of one shard and a write repeated after an unanswered attempt. An unsigned modulo passed the probe, because it gives the same shard when the count is a power of two. A unit test with three and five shards catches it.

`node benchmarks/reshard.mjs target/debug/rustsearch` copies 3017 documents from two shards to three, each a group of one member. It kills the tool halfway and continues it. It then compares the stored text and version of every ID and the shard it is on, including integers that a double cannot hold, equal and missing paging values, and more than one response of large documents. The tool must refuse a reader's token, a text field for paging, a missing index, shared members, the wrong router, another mapping, an extra document, a document that differs only in its source or only in its version, and an old shard with a document of another shard.

It also kills two of three members of a group, after a write that the third one missed. The copy from the survivor is refused without the option, holds every document the survivor had with it, and accepts new writes.

Ten deliberate defects in the tool each made this check fail, among them numbers read as doubles, dropped versions and each skipped comparison.

Not covered: writes during a copy, a leader change during a copy, more than two shards under faults, routers on other hosts, load, and a comparison of placement with OpenSearch.
