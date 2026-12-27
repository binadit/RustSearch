# RustSearch - a Rust alternative to OpenSearch for local full-text search

Search JSON documents with a single native binary, a directory on disk and a familiar HTTP API. RustSearch uses [Tantivy](https://github.com/quickwit-oss/tantivy) for indexing and implements a growing subset of the OpenSearch REST API and Query DSL. No Java installation, JVM or external database required.

[Install](docs/installation.md) · [Docker and offline OCI](docs/container.md) · [Resumable imports](docs/import.md) · [AI agents](AGENTS.md) · [OpenAPI](docs/openapi.json) · [API compatibility](#opensearch-compatibility) · [Product search](#search-products-by-ean-and-count-distinct-models) · [Benchmarks](#measure-it-yourself) · [Roadmap](docs/plan.md) · [Apache 2.0](LICENSE)

**0.2.0-beta.3** runs on loopback. Start with disposable copies of your data on a trusted machine. The CLI supports optional [bearer tokens](#control-local-access). Authentication is off by default. Keep the HTTP listener private.

**Which version do I need?** The downloads below are for `0.2.0-beta.3`. Features marked main only in these documents are included in beta.3. Later changes on the [main branch](docs/installation.md#build-from-source) are not. The earlier beta.2 lacks HTTPS, identity providers, snapshots over HTTP and [state transfer fixes](docs/cluster.md) for the experimental write group. Its [contract](https://github.com/binadit/RustSearch/blob/v0.2.0-beta.2/docs/openapi.json) lists what it has. Beta.1 also lacks conditional document writes, explicit index refresh, multi-search, numeric metrics and local active/passive failover. Use the [beta.1 contract](https://github.com/binadit/RustSearch/blob/v0.2.0-beta.1/docs/openapi.json) with that binary.

## Why build another search engine?

We wanted to answer “Which invoices mention freight?” without first answering “How much heap should I give the JVM?” RustSearch puts the index next to your application. The garbage collector is welcome to take the afternoon off.

A practical detail matters for search results. Twelve matching shoe sizes might represent just two models. RustSearch can return both counts in one query. You can also embed [the distinct counter](facets) in a Rust application without running the server.

## Install RustSearch

**Homebrew on Apple Silicon**

```sh
brew tap binadit/rustsearch https://github.com/binadit/RustSearch.git
brew install --cask binadit/rustsearch/rustsearch-cli
```

The cask installs the Developer ID signed and Apple-notarized CLI. For other Homebrew platforms see [installation options](docs/installation.md).

**Linux x86-64 and ARM64**

```sh
curl -fsSL https://github.com/binadit/RustSearch/releases/download/v0.2.0-beta.3/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
```

**Start the server**

```sh
rustsearch --data "$HOME/.local/share/rustsearch/demo" --bind 127.0.0.1:19264
```

[Inspect the installer](install.sh) · [Prerelease files](https://github.com/binadit/RustSearch/releases/tag/v0.2.0-beta.3) · [Troubleshooting](docs/installation.md)

**Build main from source.** Use Git, a native compiler, Rust 1.98.1 and Cargo via rustup. These commands build a local executable and leave installed copies untouched. For the published beta source, see [Build from source](docs/installation.md#build-from-source).

```sh
git clone https://github.com/binadit/RustSearch.git
cd RustSearch
cargo +1.98.1 build --locked --release -p rustsearch-server --target-dir target
./target/release/rustsearch --version
demo=$(mktemp -d)
printf 'Demo directory: %s\n' "$demo"
./target/release/rustsearch --data "$demo" --bind 127.0.0.1:19264
```

This checkout reports `rustsearch 0.2.0-beta.3` or, after the release, `rustsearch 0.2.0-beta.3+main`. Keep the printed directory path for the restart test. Leave this terminal open. Port 19264 keeps the demo separate from an existing OpenSearch instance. The default port is 9200. To run directly from a checkout, use `cargo run --locked -p rustsearch-server -- --data ./target/demo --bind 127.0.0.1:19264`.

## Index and search JSON in three requests

In a second terminal, check the server and index a support ticket. Use a fresh demo directory so the sample IDs cannot overwrite real records.

```sh
base=http://127.0.0.1:19264
curl -fsS "$base/healthz"

curl -fsS -X PUT "$base/tickets/_doc/1" -H 'Content-Type: application/json' \
  -d '{"subject":"Printer offline","open":true,"owner":{"team":"IT West"}}'
```

Find open printer tickets for exactly **IT West**. The first write created the index. The subject supports full-text search and the team name has an exact keyword field.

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

Expect one hit with `_id` equal to `"1"` and the original JSON under `_source`. Stop with Ctrl+C. Start with the same directory and run the search again. The ticket is still there. So is the printer problem.

### Add fields after the first write

```sh
curl -fsS "$base/tickets/_update/1" -H 'Content-Type: application/json' \
  -d '{"doc":{"owner":{"city":"Breda"},"priority":3}}'
curl -fsS "$base/tickets/_mapping"
curl -fsS "$base/tickets/_source/1"
curl -fsS "$base/tickets/_mget" -H 'Content-Type: application/json' -d '{"ids":["1","2"]}'
```

The update keeps `owner.team`, adds `owner.city` and creates a numeric `priority`. Partial updates merge objects recursively and replace arrays in full. Multi-get returns results in request order, including a missing entry for ID 2.

- **Automatic mapping.** A first document or bulk write creates an index. RustSearch infers `text` with an exact `.keyword` subfield for strings and `boolean`, `long` or `double` for other scalar values. Mixed integer and fractional values for a new field in one batch produce a double. Nulls, empty arrays and empty objects supply no type. A first write needs at least one typed field.
- **New fields.** Each write that adds fields rebuilds the index once from live documents. Readers can use the previous generation until the new one commits. Writers to that index wait. Allow disk space for both generations and batch new fields together on large imports. Existing types remain fixed.
- **Strict mapping.** Creating the index explicitly fixes the schema. Older indexes without generation metadata also stay strict. Declare dates explicitly. Use a new index and reimport the original JSON to change a type.
- **[Index templates](docs/templates.md) (main only).** Set a mapping once for a family of new indexes such as `inventory-*`. Reuse mappings with up to 16 component templates. Preview with POST `/_index_template/_simulate_index/inventory-day1`. The [older `_template` form](docs/templates.md#older-templates) works where no index template matches. Higher priority wins. Existing indexes keep their schema.
- **Object arrays.** Ordinary object paths flatten across items. On main, use an explicit [nested mapping](docs/nested.md) to require color, size and availability on the same variant. Keep one document per variant for individual SKU hits.

## Search products by EAN and count distinct models

Use one document per orderable variant. Store EANs as keyword strings to preserve leading zeroes, prices as integer cents and names as text. These three sample variants share a brand.

```sh
curl -fsS -X PUT "$base/shoes" -H 'Content-Type: application/json' -d '{
  "mappings":{"properties":{
    "ean":{"type":"keyword"},"brand":{"type":"keyword"},"model":{"type":"keyword"},
    "name":{"type":"text"},"size":{"type":"long"},"cents":{"type":"long"}
  }}
}'

curl -fsS "$base/shoes/_bulk" -H 'Content-Type: application/x-ndjson' --data-binary @- <<'NDJSON'
{"index":{"_id":"a"}}
{"ean":"0042","brand":"Acme","model":"Trail","name":"Trail shoe","size":42,"cents":8900}
{"index":{"_id":"b"}}
{"ean":"0043","brand":"Acme","model":"Trail","name":"Trail shoe","size":43,"cents":9100}
{"index":{"_id":"c"}}
{"ean":"0142","brand":"Acme","model":"City","name":"City shoe","size":42,"cents":7500}
NDJSON

curl -fsS "$base/shoes/_search" -H 'Content-Type: application/json' \
  -d '{"query":{"term":{"ean":"0042"}}}'
```

The exact lookup returns variant `a`. Now find the cheapest shoe below 100 euros and count all matching variants and models per brand.

```sh
curl -fsS "$base/shoes/_search" -H 'Content-Type: application/json' -d '{
  "size":1,
  "query":{"bool":{
    "must":{"match":{"name":"shoe"}},
    "filter":{"range":{"cents":{"lt":10000}}}
  }},
  "sort":[{"cents":"asc"}],
  "aggs":{"brands":{
    "terms":{"field":"brand"},
    "aggs":{"models":{"cardinality":{"field":"model"}}}
  }}
}'
```

The first hit is `c`. The Acme bucket contains `doc_count: 3` and `models.value: 2`. Counts cover all filtered hits before pagination. Each document contributes once per bucket. Cardinality skips missing values and deduplicates lists. Single cardinality children of terms without an order must share one keyword field. On main, [cardinality](docs/bucket-metrics.md#cardinality) also works at the top level, next to other metrics and in every bucket. Bucket keys are strings.

RustSearch computes exact counts within its limits and rejects overly broad aggregations. OpenSearch can approximate cardinality. The RustSearch-specific `distinct_by` option counts a single required scalar group key per hit. Choose either `distinct_by` or a cardinality subaggregation.

## Assess an OpenSearch migration

On main, the [offline assessment](docs/assessment.md) reviews exported
metadata for mappings, analyzers, settings, scripts and plugins. It works
without a cluster connection. Review unknowns and test the actual data,
permissions and application queries before switching clients.

For disposable local tests, [export documents over loopback HTTP or authenticated HTTPS](docs/export.md) and [compare two snapshots](docs/compare-exports.md) by ID and content hash. [Convert a verified export](docs/convert-export.md) for a new local import.

[Verify a local target](docs/verify-export.md) with a scoped read token while writes are stopped.

[Compare effective permissions](docs/compare-access.md) for all declared users and physical indexes before switching traffic.

[Rehearse a staged cutover and rollback](docs/cutover.md) on two disposable engines before attempting a migration.

## OpenSearch compatibility

Use the [OpenAPI 3.1 contract](docs/openapi.json) for endpoint schemas, example requests, bearer grants and error responses. The contract describes RustSearch's own API subset.

**Can I point my OpenSearch client at RustSearch?** For some workflows, yes. See the [official Python client checks](docs/clients.md), [Java client checks](docs/java-client.md) and the [response comparison](docs/comparison.md). The [JavaScript client test](benchmarks/client.cjs) uses the official client 3.10.0 against RustSearch and OpenSearch 3.9.0. Only the port changes. Try your own requests on a scratch index before migrating.

| Workflow | HTTP routes under `/{index}` | Semantics |
| --- | --- | --- |
| [Global refresh](docs/refresh.md) (main only) | GET or POST /_refresh | Admin only. Local readers. |
| [CAT indices](docs/cat-indices.md) (main only) | GET /_cat/indices/{index} | Admin only. One exact index, alias or stream. |
| [Global count](docs/global-count.md) (main only) | GET or POST /_count | Admin only. One count across local readers. |
| [Query validation](docs/validate-query.md) (main only) | GET or POST /{index}/_validate/query | Tells whether `_count` would run the query. `explain=true` adds the reason of a refusal. The global form requires admin. |
| [Global mappings](docs/global-mapping.md) (main only) | GET /_mapping or /_mappings | Admin only. Scoped reads also support /{index}/_mappings. |
| [Segments](docs/segments.md) (main only) | GET /_segments and /{index}/_segments | Admin only. Current searchable segments. |
| [Flush](docs/flush.md) (main only) | GET or POST /_flush and /{index}/_flush | Unix writer, admin only. Synchronizes committed directories. |
| [CAT aliases](docs/cat-aliases.md) (main only) | GET /_cat/aliases?format=json | Admin only. Inspect local bindings and write status. |
| [CAT count](docs/cat-count.md) (main only) | GET /_cat/count?format=json | Admin only. Count all live documents or select one target. |
| [Document statistics](docs/stats.md) (main only) | GET `/{index}/_stats/docs` or `/_stats/docs` | Physical deletions vary after merges. Global counts require admin. |
| [Sizes, search targets and caches](docs/stats.md#sizes-and-search-targets-main-only) (main only) | `_stats`, `_search_shards` and `_cache/clear`, global or for one name, `_nodes/stats` and `_cluster/stats` | Admin only. Logical bytes. There are no caches to clear. |
| Index management | PUT, GET, HEAD and DELETE on the index, GET `/_mapping`, GET [`/_settings`](docs/settings.md) [adding fields](docs/put-mapping.md) with PUT or POST `/_mapping` or `/_mappings` and [field capabilities](docs/field-caps.md) (main only) | Explicit mappings are strict. Existing fields keep their type. Creation accepts only one shard and no replicas. DELETE removes the index. |
| [Increment a counter](docs/increment.md) (main only) | POST `/_update/{id}` | One checked addition to an existing long. Protect retries with both revision guards. |
| Documents | PUT, GET and DELETE `/_doc/{id}`, POST `/_update/{id}` | PUT replaces a document. Update requires an existing document. On main, [POST with an ID, op_type and upserts](docs/document-forms.md) are accepted as well. |
| Create only | POST `/_doc` for a generated ID, PUT or POST `/_create/{id}` for a known ID | A create-only collision returns HTTP 409. Save the generated `_id` for later retrieval. |
| [Explain a score](docs/explain.md) (main) | GET or POST `/_explain/{id}` | Supply one query. Check `matched` even if the score is zero. |
| [Dictionary decompounding](docs/decompound.md) (main only) | Explicit word list on both analysis routes | Inspect tokens without changing indexed text. |
| [Global analysis](docs/analyze.md) (main) | GET or POST `/_analyze` | Admin only. One text string with the local default, standard, keyword, [rs_fold_v1](docs/fold.md) or [Dutch and English stemming](docs/stemming.md) analyzer. |
| Index analysis (main) | GET or POST `/{index}/_analyze` | Read grant. Use one text string with either a text or keyword field or a supported analyzer. Offsets are UTF-16 code units. |
| Refresh (main) | GET or POST `/_refresh` | Write permission. Reopen the committed local reader. Writes already refresh synchronously. A follower stays on its current snapshot. |
| Retrieval | GET or HEAD `/_source/{id}`, GET or POST `/_mget` | Up to 256 IDs and 16 MiB per multi-get response. [Global multi-get](docs/global-mget.md) on main requires admin access and one target per ID. |
| [Stream retention](docs/retention.md) (main only) | Local Unix extension | Preview first. An administrator can quarantine one sealed generation. Files remain on disk. |
| [Data streams](docs/streams.md) (main only) | Up to 16 local generations | Explicit creation, create-only events, mandatory @timestamp. Deletion retains files in quarantine. Unix rollover restricts search to sorted match_all or a sorted keyword term. No replication. Use a disposable catalog. |
| [Ingest pipelines](docs/ingest.md) (main only) | Admin CRUD and simulation | Nine processors including split, join and strict type conversion on explicit single-document, scoped and global bulk writes. Definitions stay local. |
| [Minimum matches](docs/minimum-match.md) (main only) | bool and text match | Signed counts, percentages and conditional rules. |
| [Search request forms](docs/search-forms.md) (main only) | exists, track_total_hits, size and from in the URL, string sorts, version and seq_no_primary_term | The total is always exact. exists reads keyword, numeric, boolean and date fields. |
| [Bool inside bool](docs/bool.md) (main only) | bool as a clause of bool, match_none | Up to 5 levels and 32 clauses in all. Patterns, fuzziness and joins stay on the outermost level. |
| [Scores and a later filter](docs/score-forms.md) (main only) | constant_score, dis_max, boost, post_filter | Boost 0 to 100, tie_breaker 0 to 1. Same clauses and levels as an inner bool. |
| [Scroll](docs/scroll.md) (main only) | One sorted physical index | Admin only. Send the latest ID in the body. |
| [Collapse](docs/collapse.md) (main only) | Single-valued keyword, long sort and ascending ID | Up to 1,000 groups including skipped groups. Optional inner IDs and sort keys. |
| [Nested aggregation](docs/nested-aggregation.md) (main only) | Count child objects and group by keyword | Repeated values count once per child. |
| [Composite](docs/composite.md) (main only) | One keyword source with after_key | Ascending pages of up to 1,000 groups. |
| [Delete by query](docs/delete-by-query.md) (main only) | POST /{index}/_delete_by_query on one physical index | Up to 10,000 documents per request under the index write guard. Needs read and write grants. No slices. |
| [Update by query](docs/update-by-query.md) (main only) | POST /{index}/_update_by_query on one physical index | Rewrites up to 10,000 matches, optionally adding a delta to one long field. Any refused document stops the request before writing. Needs read and write grants. |
| [Metrics per group](docs/bucket-metrics.md) (main only) | Numeric and distinct counts at the top level and under terms, range, date_range, filters and histograms, terms order | Exact within 100,000 matches. Order by count, key or metric. Up to 64 numeric ranges. |
| [Filter buckets](docs/filter-aggregation.md) (main only) | filter and named filters by query, missing | Count matching documents and compute numeric metrics before pagination. |
| [Date histograms](docs/date-histogram.md) (main only) | UTC, fixed offsets or local days in five named zones | Up to 1,024 positions. Named zones track daylight saving for calendar days in 1970 through 2099. |
| [Bucket pipelines](docs/bucket-pipeline.md) (main only) | Numeric histogram summaries, running totals and differences, plus sums, averages, statistics and tied extrema over date histogram counts | Includes empty buckets when present and returns all tied extrema. |
| [Numeric histograms](docs/histogram.md) (main only) | Top-level histogram over long or double fields | Up to 1,024 positions, counting a document once per bucket. |
| [Exact vector search](docs/vectors.md) (main only) | knn on one mapped field or rustsearch_rrf | Squared L2 with one optional term filter. Rank fusion shares the filter with text search. No approximate graph or embedding generation. |
| [Query BM25](docs/bm25.md) (main only) | Opt-in rustsearch_bm25 on a single text match | Tune term frequency saturation and field length normalization per clause. |
| [Field weights](docs/field-boost.md) (main only) | multi_match with title^3 | Add weighted matches per token. All query tokens must match. |
| [Multi-index search](docs/multi-search.md) (main only) | GET or POST /first,second/_search | Admin only. Match all or filter by one exact keyword term, sort by a long field. No score merging or aggregations. |
| [Multi-index counts](docs/multi-count.md) (main only) | GET or POST /first,second/_count | Admin only. Up to 16 physical indexes. A missing target fails the request. |
| [Spelling suggestions](docs/suggest.md) (main only) | One missing word on a text field | Returns at most ten candidates with live document frequencies, separate from hits. |
| [Prefix and wildcard](docs/patterns.md) (main only) | Up to four patterns | Broad expansions can now return HTTP 400. Narrow the literal prefix. |
| [Keyword patterns](docs/regexp.md) (main only) | One bounded regexp | Two literal characters first, 128 matched terms at most. |
| [Autocomplete](docs/autocomplete.md) (main only) | One match_bool_prefix clause | Up to 128 distinct completions. A trailing space completes the last text token. |
| [Point in time](docs/pit.md) (main only) | Stable match-all exports for admins | One physical index, up to 20,000 documents and 8 MiB of source and IDs. Fixed lifetime up to 60 seconds. |
| [Highlights](docs/highlight.md) (main only) | Whole text values for a single string match | HTML-escaped output with fixed em tags. Use _source for original text. |
| [Phrase proximity](docs/phrase.md) (main only) | Two text tokens with slop 1 to 8 | Each match must occur in a single value. Local scoring differs from Lucene. |
| [Typo tolerance](docs/fuzzy.md) (main only) | One explicit fuzzy clause | Up to two edits. Search responses mark approximate candidates. |
| [Cursor pagination](docs/search-after.md) (main only) | search_after with a long and _id | No shared snapshot across pages. |
| [Server tables](docs/cat-shards.md#the-server-itself) (main only) | GET `/_cat/nodes`, `/_cat/cluster_manager`, `/_cat/master`, `/_cat/plugins`, `/_cat/pending_tasks`, `/_cluster/pending_tasks`, `/_cluster/settings` | Admin only. Describes the server that answers. No memory, processor or address columns. |
| [Tasks](docs/tasks.md) (after beta.3) | `/_tasks`, `/_cat/tasks`, `/_tasks/{task_id}/_cancel` and `wait_for_completion=false` on copies and changes by query | Admin only. Results stay in memory until a restart. A stopped change by query can be partly applied. |
| [Close and open](docs/close.md) (main only) | POST `/{index}/_close`, POST `/{index}/_open` | Admin only, on a standalone server. Keeps the files and frees one of the 32 open places. |
| [Write block and clone](docs/block.md) (main only) | PUT `/{index}/_block/write`, PUT or POST `/{index}/_clone/{target}` | Admin only. Refuses document writes until removed. A clone keeps versions and revisions. |
| [Snapshots](docs/snapshots.md) (main only) | `/_snapshot/{repository}/{snapshot}` with `_restore`, `_status` and `_clone` | Admin only, on a standalone server started with `--backup-root`. After beta.3 also on the leader of a write group, without `_restore`. Local directories, and after beta.3 [S3 buckets](docs/snapshots-s3.md), not yet tested against a real store. Holds documents in clear text. |
| [Search templates](docs/search-template.md) (main only) | Stored or inline Mustache templates for `_search` and `_msearch` | A bounded part of Mustache. Values are always escaped as JSON. Storing and rendering need admin access. |
| [Search pipelines](docs/search-pipeline.md) (main only) | Admin CRUD and explicit selection | One term filter applied before counting. |
| Bulk | PUT or POST `/_bulk` | NDJSON, up to 10,000 actions. [Global bulk](docs/global-bulk.md) on main requires admin access and existing physical indexes. Use `index`, `create` or `delete` once per ID. Only delete always requires `_id`. On main, [`update`](docs/document-forms.md#update-actions-in-a-bulk-request) merges or upserts and requires `_id` as well. |
| Search and count | GET or POST `/_search` and `/_count` with JSON | `match_all`, `match`, `multi_match`, `match_phrase`, `prefix`, `wildcard`, `term`, `terms`, `ids`, `range` and `bool`. One sort key. |
| Aggregations | `aggs` or `aggregations` in `/_search` | Terms buckets with optional distinct keyword counts. Numeric metrics require main. |
| Multi-search (main only) | GET or POST `/_msearch` | 1 to 32 searches per NDJSON request. [Global multi-search](docs/global-msearch.md) requires admin access and one index or alias per header. Inspect every result. |

**Send the right media type (main only).** Specify `Content-Type: application/json` or `application/x-ndjson`. Unsupported declarations return 406. The [client tests](docs/clients.md) cover OpenSearch vendor headers and a [catalog switch with rollback](docs/workflow.md).

**HTTP compression (main only).** Set `http_compress=True` in the Python client for [gzip requests](docs/transport.md). Both compressed and decoded bytes must fit the route limit. Send `Accept-Encoding: gzip` to allow compressed JSON replies. Check `Content-Encoding` before decoding.

**Check the tokenizer (main only).** Try `POST /tickets/_analyze` with `{"field":"subject","text":"Printer OFFLINE"}`. The two tokens are `printer` and `offline`. The standard analyzer uses the Tantivy index tokenizer. Punctuation and Unicode boundaries can differ from Lucene. Text tokens of 40 UTF-8 bytes or longer are skipped. The limits are 16 KiB of input text and 4,096 tokens.

**Copy an index (main only).** On an authorized local writer, send `POST /_reindex` with `{"source":{"index":"tickets"},"dest":{"index":"tickets-copy"}}`. Requires admin when authentication is enabled. This copies one committed snapshot to a new name, preserving IDs, JSON and mapping mode. Revisions start afresh. Stop upstream writes if you need a consistent cutover. Check the returned counts, verify the destination and retain the original. The copy is synchronous and limited to 100,000 documents and 256 MiB of IDs and encoded JSON. Existing targets, remote sources, scripts, filters and asynchronous jobs are rejected.

**Rotate an index (main only).** Preview [rollover](docs/rollover.md) with an optional document threshold. Choose an exact target or increment a numeric suffix. Retrying can rotate twice. Execution requires explicit opt-in because reads through the alias move to the empty index too. The previous index remains accessible by name.

**Switch reads (main only).** Use [read aliases](docs/aliases.md) to move a logical name to a replacement index and roll back. Alias grants follow the logical name. [Multi-target aliases](docs/multi-alias.md) allow read-only access to 2 through 16 physical indexes. Scoped writes require a physical index. Administrators can enable a single write target with `is_write_index: true`. Use `require_alias=true` to guard against creating a physical index after removal.

**Directory changes (main only).** On Unix a [failed directory sync](docs/publication.md) can leave a visible change, a retained generation or an offline index. Inspect the active catalog before retrying.

**Uncertain writes (main only).** Treat HTTP 500 `publication_uncertain` as an [unknown outcome](docs/commit-durability.md). Pause writes, resolve storage errors and reopen the affected writer before comparing each ID, version and source with the intended change. Never blindly replay a batch, increment or auto-ID request.

**Log writes before commit (main only).** Start a standalone Unix writer with `--translog` to record each document batch in a per-index [transaction log](docs/translog.md) before its commit. A restart applies the one batch that was logged but not committed. Once enabled, starting without the option fails. The log keeps no history and is not a backup.

**Replicate writes across local processes (main only).** `--cluster FILE` starts one member of a loopback [write group](docs/cluster.md) on Unix. The leader applies explicit index creation, removal and document writes after a majority of full copies logged them. Other members refuse writes with HTTP 503 and name the leader. A member that falls behind the retained log adopts an exact copy of the leader's indexes. A lost member is [replaced](docs/cluster.md#replace-a-lost-member) by one with a new ID, and a process that returns under an old ID without its directory is ignored. This is experimental and has no TLS.

**Spread an index over write groups (main only).** `--route FILE` starts a [router](docs/shards.md) in front of several loopback write groups, one per shard. It places each document by a hash of its ID, splits bulk requests and merges searches, counts, reads of known IDs, common aggregations and pages of a point in time or scroll. The shard count is fixed and a failed shard fails the whole read. Searches and counts can also [name other clusters](docs/shards.md#search-other-clusters), as in `items,eu:items`. A [copy tool](docs/shards.md#change-the-number-of-shards) changes the shard count. It stops the writes during the copy, or with `--live` only at the end for what changed meanwhile. This is experimental: no automatic rebalancing and no test across hosts.

**Prevent lost changes (main only).** Read `GET /tickets/_doc/1` from the writer. Copy both returned integers into the query string of a PUT, DELETE or partial update. For example, if the response contains `"_seq_no":17` and `"_primary_term":4`, use `POST /tickets/_update/1?if_seq_no=17&if_primary_term=4` with `{"doc":{"open":false}}`. On HTTP 409 fetch again and reconcile the change. See the [agent guide](AGENTS.md) for missing tokens and retries.

On main, the HTTP server also tracks a per-document `_version` starting at 1. A local deletion retains its version for 60 seconds. Snapshots from main preserve counters and original expiry times. Upgrade readers before the publisher. Legacy rs1 snapshots reset counters. [External versions](docs/versions.md) let a writer reject out-of-order events within the retention window. Use the revision pair for concurrency control. These tokens identify a local committed document. The term is a random index identifier, independent of distributed elections. Tokens survive local restarts and mapping expansion. A snapshot import builds a new index with new tokens. Read from the writer again after restoration. Older rows may lack tokens. For bulk index and delete, put both integers in the action line, for example `{"index":{"_id":"1","if_seq_no":17,"if_primary_term":4}}`. A stale item receives status 409 while unrelated valid items commit. Successful actions return fresh tokens. Distributed concurrency control remains open.

**Follow changes from PostgreSQL (main only).** The [transactional outbox example](docs/postgres-outbox.md) tracks inserts, updates and deletions for a dedicated example table and local index. Use a single dispatcher and verify outstanding requests before taking over a lost session.

**Prepare a snapshot (main only).** Convert a [typed CSV](docs/csv.md) or export a [PostgreSQL](docs/postgresql.md) or [MySQL](docs/mysql.md) table to NDJSON. Use stable IDs and retain the original export through verification.

**Resume a large import (main only).** The [NDJSON importer](docs/import.md) validates IDs and records its intent in SQLite before creating the index. The server verifies the import identifier on each write, including the first record. Use the same checkpoint with `--resume` after a crash. Use a new, dedicated target index. A restart can replay an unfinished batch, so only use this with immutable input and no other writers.

**Choose IDs for retries.** An automatically generated ID changes on every request. To prevent duplicate imports after a network failure, supply a stable ID. A bulk `create` collision returns status 409 on that item and keeps the existing document.

**Check bulk responses even on HTTP 200.** A first index-scoped batch creates the entire index atomically. Later batches report validation failures in `errors` and `items`, committing accepted rows together per index. Malformed JSON, invalid action structure or duplicate IDs reject the entire request. The [Rust library](core) exposes atomic `bulk` and per-item `bulk_partial`.

**Can I reuse my OpenSearch data directory?** Keep it intact. Import a copy of the original JSON into a fresh RustSearch directory. Compare IDs, result ordering, counts and failed writes before changing your application.

### Combine phrase, prefix and exclusion queries

Find open tickets mentioning the phrase “printer offline” or a term starting with “print”, excluding low-priority issues.

```sh
curl -fsS "$base/tickets/_search" -H 'Content-Type: application/json' -d '{
  "query":{"bool":{
    "filter":{"term":{"open":true}},
    "must_not":{"range":{"priority":{"lt":2}}},
    "should":[
      {"match_phrase":{"subject":"printer offline"}},
      {"prefix":{"subject":"print"}}
    ],
    "minimum_should_match":1
  }}
}'
```

**Source filtering on main.** In an ordinary single-index `_search` body or individual `_msearch` item, use `"_source":false` to omit the source, `"_source":["code","title"]` for selected keys or `"_source":{"excludes":["notes"]}` to drop a key. The default and `true` return the full document. Each of `includes` and `excludes` accepts one name or 1 to 64 names. Use disjoint sets of exact top-level keys, 1 to 128 ASCII letters, digits, underscores, hyphens or @ signs. A selected object or array includes its entire contents. A missing selection yields an empty object. Wildcards and dotted paths are unsupported. Use ordinary lexical searches for this feature, outside PIT, scroll, multi-index, vector and suggestion requests.

Filtering trims serialized hits after query execution. Highlights, sort keys, collapse fields and aggregations can still expose excluded values. Enforce access separately. The stored document remains intact.

**Exact terms on main.** For a single-index search or count, `{"term":{"code":{"value":"0001"}}}` and `{"term":{"code":"0001"}}` use the same exact condition. Keep identifiers as strings on keyword fields. The long form accepts only `value`. Continue using the short form in nested filters and specialized multi-index queries.

**HTTP query migration on main.** A text `match` now accepts any word by default. To preserve the earlier all-word behavior use `{"match":{"title":{"query":"boat blue","operator":"and"}}}`. Also review exclusions in `must_not`. The published beta.1 still requires all words and lacks the operator option. See [migration examples](docs/minimum-match.md). A phrase also requires their order and positions. Prefix and wildcard queries compare case-sensitive indexed terms. Use `.keyword` for an entire original string. Wildcards must start with a literal and can use up to three `*` or `?` operators without backslash escapes.

On main, [filter shops by radius](docs/geo-distance.md) with latitude-first keyword strings in a bounded `geo_distance` scan.

Each of `must`, `filter`, `must_not` and `should` accepts a single leaf or a nonempty array. An explicit nested path accepts its own bounded bool.filter. Other nested Boolean groups are unsupported. When a query has `should` clauses and no `must` or `filter`, at least one must match. Otherwise the default is zero.

### Run multiple searches and calculate prices (main only)

With the three shoes above, look up an EAN and summarize prices in a single request. Send each header and search body on separate lines, including a final newline.

```sh
curl -fsS "$base/shoes/_msearch" -H 'Content-Type: application/x-ndjson' --data-binary @- <<'NDJSON'
{}
{"query":{"term":{"ean":"0042"}}}
{"index":"shoes"}
{"size":0,"aggs":{"prices":{"stats":{"field":"cents"}}}}
NDJSON
```

Check `responses` in order. The first entry finds variant `a`. The second returns `aggregations.prices` with count 3, min 7500, max 9100, sum 25500 and avg 8500. Each result has its own `status`. A malformed batch fails before execution. A header may contain only the same index as the URL. A different target returns HTTP 403. Concurrent writes can become visible between searches in a batch.

Use the same aggregation in a single `/_search`. Top-level `stats`, `value_count`, `min`, `max`, `sum` and `avg` accept a `long` or `double` field. Single metrics return `value`. Every non-null array element counts, including duplicates. With no values, count and sum are zero and the other metrics are null. Long sums and extrema use signed 64-bit integers. A sum overflow in `sum` or `stats` returns HTTP 400. Averages and double metrics use floating-point arithmetic.

### Limits

| Resource | Limit |
| --- | --- |
| Mapping | 256 fields including subfields, 16 path segments, 128 UTF-8 bytes per path, JSON nesting depth 32 |
| Exact strings | 8,192 UTF-8 bytes. Longer virtual keywords are skipped while the text remains available. Oversized explicit keywords fail validation. |
| Query | 32 leaf clauses including up to four prefix or wildcard patterns of 128 bytes each. Up to 256 match fields in total, 4,096 bytes and 64 tokens per text query. |
| Filters and results | 4,096 values per `terms` or `ids` filter. Use string IDs. Use `term` or `range` for dates. Maximum `from + size` is 10,000. |
| Aggregations | 16 aggregations, 100,000 matched documents and a shared accounting budget of 64,000,000 bytes |
| Search output (main only) | 16 MiB of raw hit sources per page and a separate 16 MiB for bucket keys plus repeated cardinality names. These limits exclude the rest of the JSON envelope. Exceeding either returns HTTP 400. |
| Multi-search (main only) | 1 MiB request, 16 MiB combined response. Reduce the batch or page size on HTTP 413. |
| Local server | 32 indexes, 8 MiB request body, 16 active tasks |

During a burst, up to 160 search or count requests with bodies of at most 64 KiB can wait up to 250 ms for an execution slot. This timeout covers queueing only. On main, document mutations, bulk and reindex return HTTP 429 immediately when fewer than two slots are free. They leave the last slot for other requests. Larger requests cannot queue. Limit concurrent imports at the client.

## Explore your data in the dashboard

Open [the local dashboard](http://127.0.0.1:19264/_dashboard) at the demo port. Browse indexes, document counts and field types. Edit a JSON query, press Ctrl+Enter or Command+Enter to run it and copy the JSON response. If authentication is enabled, enter an admin token. Lock the dashboard or reload the page to clear it from memory.

For scripted checks, use `GET /_cat/indices?format=json`, `GET /_nodes`, `GET /_nodes/_local` and `GET /_cluster/health`. Main also has [shard and segment tables and the health of one index](docs/cat-shards.md). Health describes local open readers. Check disk health and replication separately.

## Connect an AI client with MCP

The optional [read-only MCP bridge](docs/mcp.md) on main exposes
`rustsearch_search`, `rustsearch_count` and `rustsearch_group_counts` over stdio on Unix with Node.js 22+.
Give it a dedicated read token for one physical index containing only data
the client may see. Search returns at most ten hits including source fields.
Use grouped counts to count unique products by brand across all matching variants, optionally at a specific date.
Run the matching local server and bridge from the same checkout.

## Control local access

On main, serve [HTTPS](docs/tls.md) with `--tls-cert PEM --tls-key PEM`. Members of a write group and shard routers accept it too. The listener stays on loopback. Accept [tokens of an identity provider](docs/identity.md) with `--identity-file PATH`.

On main, enable [redacted local response events](docs/access-events.md) with `--audit-access` alongside `--auth-file`. Use `--audit-file PATH` for a [durable trail](docs/audit-trail.md) that names the grant behind each request.

On main, a dedicated `monitor` grant or administrator key can inspect [worker occupancy, queue limits and refusals](docs/admission.md) with GET /_rustsearch/admission.

For Unix CLI deployments, supply `--auth-file PATH`. Use a private, regular file with mode `0600`, up to 64 KiB and 128 nonempty lines. Generate each unique token with `openssl rand -hex 32`. The following placeholders represent 64 lowercase hexadecimal characters each.

```text
<first-token> admin
<second-token> read:tickets write:tickets read:shoes
```

On main, a [single-document source grant](docs/rotation.md#restrict-one-token-to-selected-fields-on-a-single-document) restricts one Unix CLI token to named scalar fields on one physical document. Revoke it before reusing any of those names.

Send `Authorization: Bearer <token>`. Restart the process after changes. See [token rotation](docs/rotation.md) for staging and revocation. A write grant allows document changes including implicit index creation. Grant read access separately for searches and retrieval. Global APIs including health checks and explicit index creation or deletion require admin access. Keep keys outside data directories and source control. The dashboard assets are public. Its data requests use the same access checks as API clients.

## Replication and offline restore

A single writer can publish snapshots with `--publish DIRECTORY`. A read-only process can follow that directory with `--follow DIRECTORY`. Keep each data directory separate from the feed. Monitor `GET /_rustsearch/replication` for the role and latest snapshot status. A follower can lag behind the publisher.

On main, use `rustsearch --data DIRECTORY --verify-index NAME` on a stopped local catalog to [check active segment files](docs/verify-index.md). The check performs no repair.

For offline recovery, run `rustsearch --data NEW_DIRECTORY --restore FILE` with a trusted snapshot and a destination that does not exist. This command exits after rebuilding the indexes. Start the server separately and compare IDs, document counts and representative queries before switching applications. See [replication and recovery](docs/replication.md).

**Local failover (main only).** Use `--failover` for an active and standby process sharing the same local data directory, fixed bind address and port, and required `--auth-file`. This protects against process failure on one machine. It cannot recover a failed disk or host. The option excludes `--publish`, `--follow` and `--restore`. See [the operating procedure](docs/replication.md).

## Measure it yourself

From a checkout, use Bash, curl, jq and Node.js 22.13+ with `node:sqlite`. The demo and comparison scripts create and remove temporary indexes. Use disposable local servers. Omit the second port to run only RustSearch, or supply a local OpenSearch 3.9.0 port for comparison.

```sh
bash server/demo.sh 19264
node benchmarks/catalog.mjs 19264 19263
node benchmarks/write.mjs 19264 19263
node benchmarks/dynamic.mjs 19264 19263
```

The [catalog test](benchmarks/catalog.mjs) checks 42 synthetic variants, 61 queries, 70 independent SQLite comparisons, a model versus accessories and five book searches. The [document test](benchmarks/dynamic.mjs) covers 15 ticket and sensor queries. The [write test](benchmarks/write.mjs) exercises invalid records, retries and missing values. These checks cover selected behavior. Ranking quality and speed need separate measurements.

Run the official JavaScript client from a temporary directory outside the Rust workspace.

```sh
clientdir=$(mktemp -d)
npm install --prefix "$clientdir" --ignore-scripts --no-audit --no-fund @opensearch-project/opensearch@3.10.0
NODE_PATH="$clientdir/node_modules" node benchmarks/client.cjs 19264 19263
```

For a separate 100,000-document benchmark, run the short queries and the full-index counts separately. A stopwatch deserves an honest workload.

```sh
cargo build --release --locked -p rustsearch-server
node benchmarks/load.mjs 10 10000
RUSTSEARCH_WIDE=1 node benchmarks/load.mjs 1 10
```

The first run sends 10,000 checks at concurrency 10, mixing exact codes, text, filters with sorting and small facets. The second runs ten full-catalog counts of distinct codes by color at concurrency one.

## Build and verify

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

### Validate the OpenAPI contract (main only)

The optional [contract test](benchmarks/openapi.py) needs Python 3.11+ on Unix, `jsonschema` and `openapi-spec-validator`. Run it against a trusted CLI built from the same checkout.

```sh
cargo build --locked -p rustsearch-server
python3 -m venv target/openapienv
target/openapienv/bin/python -m pip install 'jsonschema==4.26.0' 'openapi-spec-validator==0.9.0'
target/openapienv/bin/python benchmarks/openapi.py target/debug/rustsearch
target/openapienv/bin/python benchmarks/openapi.py --gzip target/debug/rustsearch
```

The test validates the OpenAPI 3.1 file, starts the supplied binary on a temporary loopback port and checks every documented operation. It generates private test tokens, verifies missing and incorrect grants, sends request examples and checks actual responses against their schemas. It deletes its temporary data on exit. No existing server or credentials are needed.

Run `./check.sh` for the wider suite including dependency auditing, [process isolation](docs/isolatie.md) and local comparisons. The suite runs the offline route check and drift tests with Ruby.

Run `ruby docs/coverage.rb --check` to check just the inventory. It verifies the pinned method, path, operation ID and added version, regenerates the evidence labels, checks for nonempty probe files and reconciles the roadmap counts with the OpenAPI operations. The local contract narrows `_stats/{metric}` to `_stats/docs` and `_nodes/{node_id_or_metric}` to `_nodes/_local`. Pipeline paths use `{name}` in place of `{id}`. Health, admission, replication and manual stream retention are tracked separately as local operations. The check cannot verify probe behavior or upstream changes.

Generate the route inventory with Ruby 3.1+ and a checkout of the [pinned OpenSearch specification](https://github.com/opensearch-project/opensearch-api-specification/tree/1687111aaf6d3983811be203b021bfb3fbd814b6).

```sh
ruby docs/coverage.rb /path/to/opensearch-api-specification > target/coverage.json
```

When updating the upstream pin, [verify the namespace files](docs/extensions.md) first. Review the regenerated TSV and update `BASELINE` in `docs/coverage.rb` with the SHA-256 of the first three tab-separated columns in file order, excluding the header and retaining one LF per row.

The specification includes plugins and routes outside the benchmark version. The [development plan](docs/plan.md) distinguishes tested scenarios from full compatibility. OpenSearch is an independent project. RustSearch is licensed under [Apache 2.0](LICENSE).

See the [independent pilot guide](docs/pilot.md) to test installation, migration and recovery on disposable data.

Before migration, [inspect scoped metadata](docs/assess-https.md) and [compare effective reads](docs/compare-reads.md) on selected documents.

For a suspected vulnerability, follow the [private reporting instructions](SECURITY.md).
