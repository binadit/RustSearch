# Refresh committed local readers

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `GET /_refresh` or `POST /_refresh` without a body or URL options.
With CLI authentication, both methods require an administrator token.
To reload only one ordinary physical index, use `GET /tickets/_refresh`
or `POST /tickets/_refresh` with write access to that index.

Writes are synchronous. A successful write is already visible to the
next local search. An explicit refresh reopens committed reader state.
It can help after a reader reload error. It does not write documents,
flush buffers, trigger replication or wait for a remote node.
On a read-only follower it reloads the locally installed generation.

For example, on a private loopback instance without authentication, run

```sh
curl -fsS -X POST http://127.0.0.1:19264/_refresh
```

A catalog with one ordinary index, a read alias and two online
generations of one stream returns

```json
{"_shards":{"total":3,"successful":3,"failed":0}}
```

The global operation visits every ordinary physical index and online
stream backing once, including sealed generations. Aliases, offline
quarantine and snapshots do not add readers. An empty catalog returns
three zeroes. A single-target refresh still rejects aliases and streams.

The server holds a catalog read guard and takes one writer mutex at a
time. A refresh can wait for an in-progress write. Readers reloaded
earlier can observe different commits from those reloaded later. If
one reload fails, the request fails without a success summary. Readers
already reloaded remain usable. Correct the underlying problem and retry
the refresh. Reconcile any ambiguous write before resubmitting it.

## Compare locally

Run `node benchmarks/refresh.mjs RUSTSEARCH_PORT OPENSEARCH_PORT` only
against idle, disposable loopback servers. The script creates uniquely
named test resources, checks counts relative to each server's baseline
and removes its own resources. Global refresh also touches other open
readers, so use isolated test catalogs. RustSearch retains the retired
stream files in the disposable catalog.
