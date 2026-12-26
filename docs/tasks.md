# Long requests: list, stop and let them run

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On main, after 0.2.0-beta.3, a server shows the requests it is working on, can stop some of them, and can finish a copy or a change by query after the client has left. All routes need an admin token when authentication is on.

## Continue without waiting

Add `wait_for_completion=false` to `POST /_reindex`, `POST /{index}/_update_by_query` or `POST /{index}/_delete_by_query`. The reply comes at once and names the task:

```sh
base=http://127.0.0.1:9200
curl -fsS -X POST "$base/_reindex?wait_for_completion=false" \
  -H 'Content-Type: application/json' \
  -d '{"source":{"index":"tickets"},"dest":{"index":"tickets-new"}}'
# {"task":"local:1790000000000001"}
curl -fsS "$base/_tasks/local:1790000000000001"
```

Repeat the second request until `completed` is `true`. Then there is either a `response`, the same object that a waiting client would have received, or an `error`. A refused request, such as a copy to an existing index, also ends as an `error` in the task and not in the first reply. Always read the task before you rely on its work.

- The last 128 results are kept in memory. A restart or crash loses them and stops running work. Then compare the documents themselves before repeating a change.
- At most 16 tasks can run this way. The next one gets HTTP 429 and does not start.
- The body may hold up to 64 KiB. The option needs an admin token, also for a change by query that a token with read and write grants may otherwise make. HTTP 403 means that nothing started.
- An [audit file](audit-trail.md) records the first reply of such a request. The outcome of the task is not in it.
- A [shard router](shards.md) refuses the option.

## See what runs

| Request | Answer |
| --- | --- |
| `GET /_tasks` | Running tasks, grouped under the one node `local` |
| `GET /_tasks?group_by=none` | The same as a plain list |
| `GET /_cat/tasks?format=json` | One row per task |
| `GET /_tasks/{task_id}` | One running task, or the result of one that ran without a waiting client |

`actions` selects by name, with `*` for any text and commas between names. `detailed=true` adds the method and path. Queries and documents are never shown.

Searches and counts, multi-searches, bulk writes, copies, clones, changes by query, segment merges, snapshots and restores are tasks. Other requests are not listed, also not single document writes. The list describes the server that answers, not a whole [write group](cluster.md).

## Stop one

```sh
curl -fsS -X POST "$base/_tasks/local:1790000000000001/_cancel"
curl -fsS -X POST "$base/_tasks/_cancel?actions=*reindex"
```

The reply lists what was asked to stop. The stopped request ends with HTTP 400 and type `task_cancelled_exception`. Its worker stops at its next check, so it can hold its place a little longer. A change by query first finishes the batch it is writing, up to `scroll_size` documents.

- A search or count has no other effect. A stopped copy leaves no index, unless it was just finishing: check whether the destination exists.
- **A change by query can be partly applied.** Read the documents before you repeat an increment.
- Bulk writes, merges, snapshots and restores cannot be stopped. By number that returns HTTP 400, and a selection by action skips them.
- A request to stop tasks without a number or `actions` returns HTTP 400. RustSearch does not stop everything by accident.
- A number that is unknown or has ended returns HTTP 404.

Not supported: `nodes`, `parent_task_id`, `group_by=parents`, `wait_for_completion` on the list, changing the speed of a task, and `wait_for_completion=false` on other routes. [Search deadlines](admission.md#limit-a-search-task-on-main) stop a slow search without an administrator.

## Evidence

`server/tests/tasks.rs` runs a copy and both changes by query without a waiting client, stops a copy of 45,000 documents twice, checks that the name is free again and covers the refusals and grants. `node benchmarks/tasks.mjs PORT` runs in `check.sh`. The comparison with OpenSearch has not been run yet.
