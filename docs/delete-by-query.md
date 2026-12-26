# Delete the documents that match a query (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

`POST /{index}/_delete_by_query` deletes every document of one physical
index that matches a query. The body names the query.

```sh
curl -sS -X POST http://127.0.0.1:19264/tickets/_delete_by_query \
  -H 'Content-Type: application/json' \
  -d '{"query":{"bool":{"filter":[{"term":{"open":false}},{"range":{"minutes":{"gte":120}}}]}}}'
```

```json
{"took":41,"timed_out":false,"total":358,"deleted":358,"batches":1,"version_conflicts":0,"noops":0,"retries":{"bulk":0,"search":0},"throttled_millis":0,"requests_per_second":-1.0,"throttled_until_millis":0,"failures":[]}
```

Count with the same query first. A deletion cannot be undone.

## What the request does

The request takes the write guard of the index, searches, deletes what it
found and repeats until nothing is left to delete. No other write to the
index runs in between. Exactly the documents that matched when the
request began are deleted, and a document written while it waited in line
is judged by the query like any other. There is no snapshot that can go
stale, so `version_conflicts` is always 0.

- `query` is required and accepts what [count](../README.md#opensearch-compatibility) accepts. A
  request without a query deletes nothing and returns 400.
- `max_docs` in the body or in the URL deletes at most that many of the
  matching documents, 1 to 10000. Which ones is not defined.
- `scroll_size` sets the documents per batch, 1 to 10000. The default is 1000.
  `batches` reports how many ran.
- `refresh`, `conflicts=abort`, `conflicts=proceed` and
  `wait_for_completion=true` are accepted and change nothing. A deletion
  is visible to searches when the response arrives.
- A deleted ID continues its version when it is written again, as after
  a single delete.

## Limits

- One request deletes at most 10000 documents. When more match and
  `max_docs` is absent, the request returns 400 and deletes nothing.
  Repeat with `max_docs` until `total` is 0.
- An index remembers at most 32768 deletions of the last minute. A
  request that needs more room stops with HTTP 429 `busy` between two
  batches. Wait a minute and repeat it.
- After any error response a part of the matching documents can already
  be gone. The same request is safe to repeat. Count with the same query
  to see what is left.
- Other writes to the index wait until the request ends.
- Only one physical index. An alias or a data stream returns 400, a
  missing index 404. There is no `POST /_delete_by_query` across indexes.
- No `slices`, rethrottling, `q`, routing, sort or script. Each returns 400.
- On main an admin can add `wait_for_completion=false` and read the result
  later as a [task](tasks.md).
- To change matching documents instead, use [update by query](update-by-query.md).

## Access

With an auth file the token needs both `read:INDEX` and `write:INDEX`.
The response tells how many documents match a query, which a write-only
token must not learn. A filter grant, a source grant and a token with
only one of the two grants get 403.

## Replicated modes

In a [local write group](cluster.md) only the leader accepts the request.
Every batch is one log entry that all members apply. A request that
fails between two batches, for example with `publication_uncertain`, has
deleted the earlier batches on every member. With the opt-in
[transaction log](translog.md) each batch is logged before its commit.

## Evidence

`node benchmarks/delete-by-query.mjs target/debug/rustsearch` starts
disposable loopback servers with fresh tokens. Every expected result
comes from the rows the check generated.

- 33 requests are refused and leave all 2500 documents in place: wrong
  or partial grants, a missing or malformed query, unsupported options,
  other methods, an alias and a missing index.
- Five deletions are compared ID by ID with the generated rows: a text
  match, a `bool` filter over five batches, two with `max_docs` and one
  that matches nothing. The result is the same after a restart.
- 35000 documents: the request without `max_docs` is refused whole.
  Four sweeps of 10000 follow. One that the deletion history stops must
  return 429 after whole batches only. On a slow run the history expires
  in between and no sweep is stopped. The summary line reports how many
  were.
- Three writers run next to a deletion of 1500 documents. Every write
  they were told succeeded is present afterwards and no matching
  document is left.
- With `--translog`, a deletion of 350 documents in four batches is
  intact after the process is killed and reopened.

Seven deliberate defects in a scratch build each made the check fail: one
grant sufficing, `max_docs` not limiting a batch or ignored in the body,
no upper limit, a logical name accepted, a background run accepted and a
missing query treated as match all.

`server/tests/cluster.rs` deletes 20 of 40 documents in three batches on
the leader of three members, requires 503 on a non-leader and the same
documents on every member, and continues a deleted ID's version on the
next leader.

`node benchmarks/document-reference.mjs RUSTSEARCH_PORT OPENSEARCH_PORT` runs four deletions with fixed expectations on both servers: a keyword term, `max_docs`, no match and a range. It compares the summary fields `total`, `deleted`, `batches`, `version_conflicts`, `noops`, `failures` and `timed_out`, the counts afterwards and the error for a missing index. It passed on main and on the official OpenSearch 3.9.0 container image, so the [route inventory](routes.tsv) lists partial evidence. The limit of 10000 documents and the access rules are RustSearch choices and were not compared. Not tested: indexes above 35000
documents, nested documents and a failure between two batches.
