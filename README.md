# RustSearch — a Rust alternative to OpenSearch for local full-text search

Search JSON documents with a single native binary, a directory on disk and a familiar HTTP API. RustSearch uses [Tantivy](https://github.com/quickwit-oss/tantivy) for indexing and supports a growing subset of the OpenSearch REST API and Query DSL. No Java installation, JVM or external database required.

[Install](docs/installation.md) · [API compatibility](#opensearch-compatibility) · [Benchmarks](#measure-it-yourself) · [Roadmap](docs/plan.md) · [Nederlands](README.nl.md)

**Developer preview · local use only.** RustSearch listens on loopback and has no authentication. Use a trusted machine and disposable copies of your data. Full OpenSearch compatibility is still a goal.

## Why build another search engine?

We wanted to answer “Which invoices mention freight?” without first answering “How much heap should I give the JVM?”

OpenSearch gave us a useful query language and a familiar way to work with documents. For a local application, we wanted to keep those parts, put the index next to the application and ship a native executable. The garbage collector is welcome to take the afternoon off.

The project grew out of [Sedes](https://getsedes.com), a legal search system where five matching passages can belong to one judgment. That same counting problem shows up in retail. Twelve matching shoe sizes might represent just two models. RustSearch can return both counts in one query.

## Install RustSearch

With Git, a native compiler and Rust 1.98.1 with Cargo, run the following in a terminal. See [installation and troubleshooting](docs/installation.md) for prerequisites, paths and updates.

```sh
git clone https://github.com/binadit/RustSearch.git
cd RustSearch
cargo install --locked --path server
rustsearch --data "$HOME/.local/share/rustsearch/demo" --bind 127.0.0.1:19264
```

Leave this terminal open. Port 19264 keeps the demo separate from an existing OpenSearch instance. The default port is 9200.

## Index and search JSON in three requests

In a second terminal, check the server and index a support ticket. Use a fresh demo directory so the sample ID cannot overwrite a real ticket.

```sh
base=http://127.0.0.1:19264
curl -fsS "$base/healthz"

curl -fsS -X PUT "$base/tickets/_doc/1" -H 'Content-Type: application/json' \
  -d '{"subject":"Printer offline","open":true,"owner":{"team":"IT West"}}'
```

Now find open printer tickets for exactly **IT West**. The first write created the index. The subject supports full-text search and the team name has an exact keyword field.

```sh
curl -fsS "$base/tickets/_search" -H 'Content-Type: application/json' -d '{
  "query": {
    "bool": {
      "must": {"match": {"subject": "printer"}},
      "filter": [
        {"term": {"open": true}},
        {"term": {"owner.team.keyword": "IT West"}}
      ]
    }
  }
}'
```

Expect one hit with `_id` equal to `"1"` and the original JSON under `_source`. Stop with Ctrl+C. Start with the same data directory and run the search again. The ticket is still there. So is the printer problem.

## OpenSearch compatibility

**Can I point my OpenSearch client at RustSearch?** For some workflows, yes. The [JavaScript client test](benchmarks/client.cjs) uses the official client 3.10.0 against RustSearch and OpenSearch 3.9.0. Only the port changes. Try your own requests on a scratch index before considering a migration.

| Workflow | Available today | Important limit |
| --- | --- | --- |
| Index documents | PUT by ID, explicit mappings or inference on first write | Later writes must fit the initial schema. Include all fields in the first batch. |
| Read and change | GET, source retrieval, multi-get, partial updates, delete, NDJSON bulk | One index per bulk request. Check each item for errors. |
| Search | Full-text match, multi-match, term, terms, IDs, ranges, Boolean filters, sorting | A subset of Query DSL. Object arrays are flattened. No nested queries. |
| Count | Terms buckets and exact distinct keyword counts | Up to 100,000 matches and 16 facet fields, subject to a memory budget. |
| Operate | Persistent local indexes, health endpoint, bounded queue | Single node. No TLS, access controls, replicas or Dashboards. |

**Can I reuse my OpenSearch data directory?** No. Keep it intact. Import a copy of the original JSON into a fresh RustSearch directory. Compare IDs, result order, counts and failed writes before making any change to an application.

## Measure it yourself

Run these from the checkout with Node.js 22.13+ while the demo server is running. Each test creates and removes its own temporary index. Append a second local port to compare against a disposable OpenSearch instance.

```sh
node benchmarks/dynamic.mjs 19264
node benchmarks/catalog.mjs 19264
node benchmarks/write.mjs 19264
```

The [catalog test](benchmarks/catalog.mjs) checks 61 queries and eight independent SQLite comparisons. The [document test](benchmarks/dynamic.mjs) covers 15 ticket and sensor queries. The [write test](benchmarks/write.mjs) exercises invalid records, retries and missing values.

For a separate 100,000-document benchmark, run the short queries and the full-index counts separately. A stopwatch deserves an honest workload.

```sh
cargo build --release --locked -p rustsearch-server
node benchmarks/load.mjs 10 10000
RUSTSEARCH_WIDE=1 node benchmarks/load.mjs 1 10
```

## Use RustSearch in Rust

The workspace contains [the indexing library](core), [the HTTP server](server) and [the distinct counter](facets). Applications can compile the counter independently. Sedes uses that library without running the HTTP server.

See the [development plan](docs/plan.md) for compatibility targets, reproducible tests and remaining work. OpenSearch is a separate project. RustSearch is independently developed.

**License status** — This repository is public. No open-source license has been granted yet.
