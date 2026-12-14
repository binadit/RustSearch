# RustSearch roadmap for OpenSearch compatibility

RustSearch is designed as an alternative to OpenSearch for local full-text search.

**0.2.0-beta.1** targets local full-text search over JSON. The [quick start](../README.md) covers the working API. This plan tracks what remains before an application can migrate, validate its results and roll back safely. A checked box means the entire acceptance test for that item passed. Several open items already have working subsets.

## What counts as a replacement?

Start with OpenSearch 3.9.0 as the comparison baseline. Record the exact server version, clients, settings and plugins for each pilot. Report three outcomes independently.

1. **Workflow coverage.** The application can ingest the same data and perform the same tasks. Document every required change.
2. **API compatibility.** The existing client passes all agreed scenarios after changing only its endpoint and credentials. Document any conversion or reindexing separately.
3. **Platform compatibility.** Operations, access controls, fault recovery, dashboards, connectors and every inventoried extension have passed tests for the specified version. Keep missing behavior, unknown differences and external Java dependencies visible.

Import the [API specification](https://github.com/opensearch-project/opensearch-api-specification) at a pinned revision using [coverage.rb](coverage.rb). Supplement the inventory with [settings and behavior](https://docs.opensearch.org/latest/api-reference/), [plugins](https://docs.opensearch.org/latest/install-and-configure/plugins/) and customer scenarios. Compare each new upstream version. The [route inventory](routes.tsv) covers 783 method/path pairs from [revision 1687111](https://github.com/opensearch-project/opensearch-api-specification/tree/1687111aaf6d3983811be203b021bfb3fbd814b6). On main, 121 pairs have partial comparison evidence and 662 are unverified. For node selectors only GET /_nodes/_local is compared on single-node instances. No route has a claim of full parity. This upstream snapshot spans multiple versions and plugins. Filter each target by actual availability on the reference installation before evaluating compatibility.

Regenerate the inventory from that revision with `ruby docs/coverage.rb /path/to/spec-repo --tsv > docs/routes.tsv`. The default output is JSON. A partial row links to one reproducible probe. Retain the exact version, options, expected failures and known differences before promoting a row.

### Implementation order and exit tests

| Order | Work | Evidence required to advance |
| --- | --- | --- |
| 1 | RS-04 to RS-08, RS-15 to RS-17. Common client requests, mapping changes, optimistic concurrency, aliases and reindexing | Replay create, conflicting update, bulk retry, alias switch, rollback and restart with the same client. Compare individual failures and stored documents. |
| 2 | RS-10 to RS-14. Query DSL, analysis, aggregations, paging, nested and vector retrieval | Compare hits, order, bucket counts, empty values, cursor continuity and error responses. Measure vector recall against exhaustive search. |
| 3 | RS-19 to RS-23. Permissions, durability, distributed shards, elections and recovery | Prove access boundaries, interrupt a writer during commit, isolate a minority partition and restore a quorum. Verify all acknowledged writes and prevent dual writers. |
| 4 | RS-18 and RS-24 through RS-30. Connectors, clients, dashboards, extensions, packaging and migration | Run the inventory against each supported version, record every exception, repeat upgrades and rollback on fresh machines and obtain independent pilot results. |

Run RS-02, RS-03 and RS-09 alongside affected integrations. Keep external exposure disabled until the security checks pass. The local process takeover test does not qualify as a distributed election test.

### Development evidence after beta.1

- RS-04. [Differential test](comparison.md) saves fixtures, versions, settings, complete responses and per-field differences. All 40 workflow checks passed on two local engines. The 78 differences remain visible and require separate compatibility work.
- RS-07 and RS-08. Reviewed the expected results in [catalog](../benchmarks/catalog.mjs) and [dynamic](../benchmarks/dynamic.mjs). Both engines passed 61 catalog, five book, nine ticket and six sensor queries. The model X482 ranked above both accessories. SQLite independently checked 70 cases, including exact codes with leading zeros and a single model with black size 42 and white size 43 but no black size 43.
- RS-16. [Python 3.2.0 client](clients.md) passed on both local engines. [Java 3.11.0](java-client.md) passed index creation, document operations, count and a phrase search. [Transport checks](transport.md) exercise upload cancellation, lost acknowledgements and bounded gzip request decoding. [Vendor headers](clients.md) and a [catalog replay](workflow.md) cover discovery, stale update conflicts, selective retry, a read alias switch, restart of both private engines and rollback. [Cooperative cancellation](transport.md#active-search-cancellation) covers active scans after disconnect. [JSON response compression](transport.md#response-compression) supports gzip. Version-specific emulation and explicit server-side task cancellation remain open.

On disposable single-node RustSearch and OpenSearch 3.9.0 instances, run `node benchmarks/NAME.mjs RUST_PORT REFERENCE_PORT` for each of `catalog`, `dynamic`, `write`, `metrics`, `msearch` and `parity`. Use `node benchmarks/client.cjs RUST_PORT REFERENCE_PORT` with the official JS client installed separately. The probes create and remove temporary indexes. Use isolated instances only.

- RS-13. Both servers passed 48 numeric checks across four filtered queries. They also passed 10 numeric histogram cases, two rejected intervals, 15 UTC date histogram cases and 14 keyword-filter bucket checks with numeric children. Pipeline calculations and general sub-aggregations remain open.
- RS-15. Both passed ten scoped multi-search checks, including invalid requests. [Administrative multi-search](global-msearch.md) accepts one exact index per header. [Administrative multi-get](global-mget.md) distinguishes missing documents from unknown indexes. [Administrative bulk writes](global-bulk.md) target existing physical indexes. Scoped requests cannot switch targets. Multi-target items and patterns remain open.
- RS-21. The local crash test checks credential reload, a committed document and a new write after takeover. It shares one disk and one host.

Track each item's ID, version, method and path or feature, parameters, expected output and failure behavior, owner, dependencies, tests, evidence, deviations, intended integration and rollback. Record progress from open through implemented, tested and released. Publish exact counts and retain excluded or untested items. A different API can qualify for workflow coverage only.

## Integration and release checks

- **Design.** Identify the customer question and expected benefit. Link a host integration task where applicable. Keep generic behavior independent of domain data.
- **Build.** Write a failing test first. Deliver applicable library and host changes in the same development cycle. Keep the previous path selectable per feature. Extend REST and MCP interfaces compatibly.
- **Review.** Compare identical data. Preserve source text, stable links, exact identifiers, document sections, effective dates, quotation attribution and access rights. Investigate every unexpected change in results or order.
- **Ranking changes.** Improve nDCG@10 on both the tuning set and a reserved 30% holdout. Limit any query-type or main-set reduction to 0.01. Require perfect exact-reference and quotation checks on the reviewed set. Leave unproven changes disabled.
- **Rollout.** Run RustSearch and downstream integration checks and verify the remote revision. Test in isolation, then shadow a bounded sample without storing queries. Expand a small pilot gradually. Check readiness, errors, latency and freshness at every step.
- **Regression.** Restore the previous route and index pointer. Replay pending changes from a saved checkpoint. Retain the old index through recovery testing. Record the release, measurements and recovery actions. Require usage evidence or a documented blocker and review date.

## 0. Independent development and isolation

- [x] **RS-01** - Maintain a standalone Cargo workspace, lockfile, version, tests, core, HTTP server, CLI, examples, benchmarks and documentation. Verify the dependency graph with Cargo metadata.
- [ ] **RS-02** - Inventory indexing, search and semantic dependencies. Extract generic code once per proven module. Keep domain ranking, source adapters, authorization and database connections with the host. Pin tested revisions. The [embedded example](isolatie.md) checks the source digest, exact version and two-package dependency graph. Verification of downstream revision pins remains open.
- [ ] **RS-03** - Isolate data paths, databases, ports and CPU, memory and disk budgets. Verify that a stopped server, full test volume and failed build leave the normal host unaffected. The [process isolation test](isolatie.md) covers a stopped server, file-size limit and failed build. A native Linux probe reached ENOSPC on a private 16 MiB volume under CPU and memory quotas. A separate server stayed healthy and retry succeeded. A synthetic PostgreSQL host checks row visibility, distinct counts and recovery at six checkpoints. Full downstream host verification remains open.
- [x] **RS-04** - Run fixed inputs against both engines. Save versions, datasets, settings and outputs. Compare errors, missing fields, sorting and partial failures. Mask only declared volatile values such as elapsed time.

## 1. Indexing and the first applications

- [x] **RS-05** - Cover indexes, explicit mappings, text, exact identifiers, numbers, minor currency units, dates, booleans, arrays, objects and nested variants. Document nulls, missing values, duplicates and schema changes. Ordinary objects flatten. [Nested variants](nested.md) support explicit top-level paths and same-object filters on keyword, long and boolean fields. Deeper paths, scoring and inner hits remain outside this subset.
- [x] **RS-06** - Create, fetch, replace, partially update, delete and bulk-import JSON and NDJSON. Verify concurrent changes, versions, retries, partial failures, restarts and resumable imports without duplicates. Current tests cover item errors and retries. [Conditional writes](../benchmarks/revisions.mjs) cover conflicting single writes, ID reuse and stale deletions. [Restart tests](../server/tests/revisions.rs) also exercise mapping expansion and bulk replacement. Conditional bulk index and delete are covered, including mixed success and conflicts. [Checkpointed import](import.md) survived process termination and cold restart with 1,100 unique records. The importer commits a random identifier before sending requests. Interruptions before creation, after creation and after writing the first document are tested alongside substitution, checkpoint corruption and concurrent resume attempts. HTTP versions survive local restarts and mapping expansion. [External versions and retained deletions](versions.md) cover one writer. The expiry check passed on both engines after 65 seconds. Versioned snapshots preserve live versions and unexpired deletion records on followers and offline restore. Legacy rs1 snapshots carry no version history.
- [x] **RS-07** - Test at least 50 reviewed queries across books, tickets, sensor readings and product catalogs without requiring customer data. Verify a leading-zero EAN selects one package, a model outranks accessories and black size 42 plus white size 43 never produces a black size 43 match. The original catalog stores each variant separately. The [nested probe](../benchmarks/nested.mjs) tests a single parent with multiple variants.
- [x] **RS-08** - Compare filters, ranges, sorting and counts for brand, price, size and availability against independent database queries. Check variant counts alongside distinct model counts. [70 SQLite comparisons](../benchmarks/catalog.mjs) cover combinations of all four filters, inclusive and exclusive price boundaries, paging, empty pages and distinct model counts.
- [ ] **RS-09** - Integrate distinct counts in a host that searches document passages. Count each ruling once per court, legal area and year, even when multiple passages match. Verify filters, effective dates and access controls through REST and MCP. Page-local counts must state their scope. The [synthetic host](isolatie.md) checks page and whole-result counts separately with tenant, date and access filters. The [REST passage probe](../benchmarks/passages.mjs) compares scoped physical indexes with a synthetic fixture before and after restart. Eight [MCP](mcp.md) checks verify grouped counts over the same passages and effective years. Downstream REST and MCP verification remains open.

**First review.** Have an independent developer import the catalog and run the same searches on both engines. Demonstrate distinct counts and list any migration changes required.

## 2. Search quality and relevance

- [ ] **RS-10** - Configure language analysis, accents, compound words, synonyms, stemming, exact terms, phrases and proximity. Add field boosts, BM25 controls, Boolean combinations, minimum matches, score functions and per-hit explanations. [Dictionary decompounding](decompound.md) is available for analysis only. [Dutch and English stemming](stemming.md) requires an explicit language per text field. [Accent folding](fold.md) is opt-in on explicit text fields. [Field weights](field-boost.md) apply to multi_match with additive per-token scoring. Full best_fields semantics remain open. [Two-token phrase proximity](phrase.md) supports slop up to eight within one text value. [HTTP match](minimum-match.md) now defaults to OR and accepts explicit AND. The core library adds a Clause::MatchOperator variant. Exhaustive Rust matches may need an extra arm. Minimum matching supports signed counts, percentages and conditional rules for bool and text match on main.
- [x] **RS-11** - Provide bounded prefix search, autocomplete, typo tolerance, wildcards, regular expressions and suggestions. Keep approximate candidates separate from verified identifiers. [Prefix and wildcard](patterns.md) reject broad expansions without partial hits. [Fuzzy candidates](fuzzy.md) on main use explicit edit distances and mark approximate search responses. [Autocomplete](autocomplete.md) supports bounded match_bool_prefix. [Keyword regexp](regexp.md) supports a bounded whole-term subset. [Single-word suggestions](suggest.md) return separate approximate options. Always verify identifiers separately with an exact keyword term. Full Lucene syntax, phrase and completion suggesters remain outside this acceptance.
- [ ] **RS-12** - Cover nested and parent-child queries, geospatial search, highlighting, grouping, inner hits, stable pagination, point-in-time readers, scroll, templates, saved searches and percolation. Check highlights against original source passages. [Collapse](collapse.md) groups hits by one single-valued keyword. [Whole-value highlighting](highlight.md) supports a single text match with HTML escaping. [Cursor pagination](search-after.md) on main supports one long sort key followed by ascending _id. [Point-in-time exports](pit.md) support a bounded match-all snapshot. [Scroll](scroll.md) supports bounded sorted match-all exports. General query snapshots remain open.
- [ ] **RS-13** - Implement statistics, distinct counts, histograms, time zones, composite and nested aggregations and pipeline calculations. Publish approximation bounds. On main, [numeric histograms](histogram.md) count distinct documents per bucket with a 1024-position limit. [Date histograms](date-histogram.md) accept calendar or fixed intervals in UTC or at fixed offsets. [Nested aggregations](nested-aggregation.md) count children and one keyword field. [Composite buckets](composite.md) page one ascending keyword source. [Filter buckets](filter-aggregation.md) accept an exact keyword term with optional numeric metrics. [Pipeline aggregations](bucket-pipeline.md) reduce numeric histogram counts with sum, average, minimum or maximum. Numeric buckets also support cumulative counts and adjacent differences. Named time zones, daylight saving transitions and other pipeline paths remain open. The beta supports exact terms and per-bucket cardinality within limits. [Aggregation reference](https://docs.opensearch.org/latest/aggregations/)
- [ ] **RS-14** - Integrate vector storage, k-NN, filtered and hybrid search, reranking, model versions and reindexing. Measure recall against exact neighbors. [Exact vector search](vectors.md) on main supports explicit float32 vectors with one optional term filter and bounded squared L2 scans. The OpenSearch comparison used scalar script scoring because the local distribution lacks the k-NN plugin. Include paraphrased questions and exact references. [Vector search](https://docs.opensearch.org/latest/vector-search/)

## 3. Server, clients and data flows

- [ ] **RS-15** - Ship a native binary, Docker image, CLI and REST server. [Container](container.md) tested for non-root writes and restart with Docker on ARM64 and Podman on x86-64. [Score explanations](explain.md) cover individual documents on one reader. Non-matches report a generic reason. [Global and index-scoped analysis](analyze.md) and synchronous local reindex into a fresh destination have [comparison probes](../benchmarks/reindex.mjs). No remote or asynchronous jobs. [Global refresh](refresh.md) covers local readers. [CAT indices](cat-indices.md) lists local readers. [Global counts](global-count.md) include all online physical readers. [Global mappings](global-mapping.md) cover online physical readers. [CAT aliases](cat-aliases.md) lists local bindings. [CAT count](cat-count.md) returns one JSON row for admin users. [Document statistics](stats.md) report local live and retained deleted counts. [Multi-index search](multi-search.md) merges match-all and exact keyword pages by a shared long field. [Multi-index count](multi-count.md) accepts an explicit administrator list of physical targets. Cover index management, `_bulk`, `_search`, `_msearch`, `_count`, `_analyze`, `_explain` and `_reindex`, then complete the inventory. Reject unknown options explicitly.
- [x] **RS-16** - Run unchanged examples with the official Python 3.2.0, JavaScript 3.10.0 and Java 3.11.0 clients against the tested main build and OpenSearch 3.9.0. Check headers, authentication, compression, timeouts, cancellation, error objects and version negotiation. See [client scope](clients.md), [transport limits](transport.md) and [restart replay](workflow.md). Keep Java clients and the reference server in the test environment.
- [x] **RS-17** - Support aliases, dynamic mappings, templates, ingest and search pipelines, bounded scripting, data streams, rollover and retention. Test JSON, CSV, PostgreSQL, MySQL and ongoing changes, including out-of-order writes and deletions. Acceptance covers the local subsets below. The [version probe](../benchmarks/versions.mjs) checks stale writes and deletes on the same ID. [CSV](csv.md), [PostgreSQL](postgresql.md) and [MySQL](mysql.md) snapshots have import and resume tests. A [PostgreSQL outbox](postgres-outbox.md) exercises late commits, retries, deletes and ID reuse on one dedicated fixture. A resumable initial snapshot catches up with updates and deletions in the same fixture. General change capture and failover fencing remain open. [Local ingest pipelines](ingest.md) support nine processors including literal split, join and strict type conversion on individual writes, scoped and global bulk writes and named or inline simulation. [Search pipelines](search-pipeline.md) support one explicit term filter. [Checked increments](increment.md) support one fixed update statement on a long field. General scripts and other processors remain open. [Index templates](templates.md) select strict mappings for newly created indexes. Templates can compose up to 16 local mapping components. Administrators can preview the result before creating an index. Template settings remain open. [Aliases](aliases.md) support durable single-target changes and explicit administrator write targets. Direct PUT, POST and DELETE routes accept a single physical index and alias name. [Rollover](rollover.md) accepts an explicit new name or increments a numeric suffix. It requires opt-in for the single read target. [Multi-target reads](multi-alias.md) require a separate explicit read-only binding. Multi-target rollover, filters and automatic retention remain open. [Data streams](streams.md) support explicit creation and append-only writes with [guarded rollover](streams.md) to 16 local generations on Unix. Stream statistics expose logical segment bytes and the maximum event timestamp. Explicit deletion retires a named stream to offline storage. Multi-generation search supports sorted match_all and one exact keyword term. [Manual retention](retention.md) can move one eligible sealed generation offline. Scored stream queries across generations and automatic retention remain open. The beta expands inferred mappings by rebuilding one generation per field-adding request. Reduce rebuild cost before recommending frequent schema changes.
- [x] **RS-18** - Offer an optional MCP interface with fixed input schemas, scoped permissions and result limits. Verify equivalent filters and authorization across interfaces. Keep host tool contracts independent. The [stdio bridge](mcp.md) compares search and count with REST on a dedicated physical index. The official TypeScript SDK 1.32.2 exercises all three tools including grouped counts. This acceptance covers local stdio on Unix with Node.js 22+, one dedicated read grant for one physical index, up to 10 hits and a 64 KiB response limit. Hosted clients and downstream permissions are outside this acceptance. Passage grouping belongs to RS-09.

## 4. Operations and reliability

- [ ] **RS-19** - Before external exposure, cover TLS, authentication, rotation, roles, identity providers, tenant boundaries, index, document and field permissions and audit events. Test counts, suggestions, caches and errors for isolation. Keep query text out of logs by default. Local CLI access supports optional bearer tokens and index grants.
- [ ] **RS-20** - Verify concurrent reads and writes, durable transaction logging, refresh, flush, segment management, corruption detection and atomic swaps. Interrupt writes, merges and rebuilds. Check every acknowledged change after recovery. [Directory publication](publication.md) checks sync failures and serializes retries after catalog or generation changes on Unix. [Commit confirmation](commit-durability.md) checks directory sync and reader reload after publishing metadata. [Segments](segments.md) report current searchable data. [Explicit flush](flush.md) synchronizes committed local directories on Unix. [Offline verification](verify-index.md) checks active segment files of one stopped physical index. The [local commit probe](commit-crash.md) checks two publication boundaries and two reopens on a single index. The rebuild variant checks both sides of the CURRENT switch during dynamic mapping growth. The [merge interruption probe](merge-crash.md) stops an explicit segment merge before publication. Power loss and automatic merges with concurrent writers remain open. Reindex reports HTTP 500 publication_uncertain if the destination rename succeeded but the subsequent directory sync failed. Check the target before retrying. Full power-loss tests remain open.
- [ ] **RS-21** - Implement cluster management, sharding, replicas, leader election, quorum, rebalancing, node recovery, rolling upgrades, cross-cluster search and replication. Test partitions and node loss during writes. The beta's local publisher and follower use snapshot transfer.
- [ ] **RS-22** - Cover snapshots, incremental backup, remote storage and restore to an empty cluster. Measure recovery time and possible data loss. Test downgrades that preserve subsequent writes.
- [ ] **RS-23** - Add health, metrics, alerts, task controls, queue limits, memory accounting and overload protection. Prioritize user queries during indexing. Test repeated failures and automatic recovery. Local searches have a bounded queue. [Admission metrics](admission.md) report sampled occupancy and process-local rejection counts to authenticated CLI administrators.
- [ ] **RS-24** - Evaluate Dashboards, saved views, SQL/PPL, reports, logs and traces, alerts, anomaly detection, security analytics, ML and custom plugins per version. Record compatibility and conversion work per extension. Verify settings and rights separately. The bundled local dashboard supports basic browsing and JSON queries.

## 5. Migration, evidence and publication

- [ ] **RS-25** - Build a read-only migration assessment for mappings, scripts, analyzers, plugins and settings. Export to a documented intermediate format. Check counts, content hashes, deletions, rights and changes during transfer. [Offline assessment](assessment.md) summarizes supplied metadata only. [Export](export.md) and [compare](compare-exports.md) bounded source snapshots by ID and content hash. [Conversion](convert-export.md) includes a synthetic target readback. [Target checks](verify-export.md) compare a quiescent local physical index with an export. [Access comparison](compare-access.md) checks supplied effective read and write decisions. The transfer probe changes three records between pages of a live source PIT. An opt-in [HTTPS source](export.md#authenticated-loopback-source) has local certificate and access boundary tests. Automatic role discovery, fine-grained permissions and transient changes between snapshots remain outside the test. [Native Security probe](export-security.md) covers a scoped local reader on OpenSearch 3.9.0. External identities and field-level permissions remain untested.
- [ ] **RS-26** - Run both engines from one authoritative source. Compare responses, catch up changes and move traffic gradually. Rehearse rollback including writes after cutover. Retain the old installation until acceptance. The [local rehearsal](cutover.md) exercises two disposable engines and a synthetic change log. Durable checkpoints and replay cover interruptions after updates and deletes. The exercise requires simulated operator acceptance before retirement. Production routing and real operator acceptance remain separate.
- [ ] **RS-27** - Compare 100,000, 1 million, 10 million and 50 million documents on equal hardware. Include cold and warm caches, import and rebuilds. Test concurrency 1, 10, 25, 50, 100 and 150. Reserve concurrency 1,000 for a separate isolated stress test.
- [ ] **RS-28** - Report p50, p95, p99, errors, throughput, CPU, peak memory, index size, build time and write visibility. Repeat at least three times. For a document workload, target 80 ms search p95 with 60% search, 15% research and 25% lookups. Compare broad scoring disjunctions with small top-k limits on the standard and cancellable collectors. Stop rollout on reproducible latency or error regressions.
- [ ] **RS-29** - Have an external pilot install, migrate and restore using the guide. Publish tested coverage, deviations and reproducible measurements per version. Separate conclusions for catalog search, document search and full platform migration.
- [ ] **RS-30** - Verify clean builds, instructions, sample data, version policy, security reporting and maintenance. Review provenance, NOTICE requirements and licenses for derived code, dictionaries and models. RustSearch uses [Apache 2.0](../LICENSE).

## Evidence from earlier development runs

These historical measurements refer to pre-beta builds on a shared Mac. Repeat them on the target version and workload before making capacity decisions.

- [Catalog](../benchmarks/catalog.mjs). OpenSearch 3.9.0 and RustSearch 0.1.0 returned the expected counts, sorted IDs and brand distribution for 61 of 61 requests. Eight SQLite checks compared stock, price ranges, pagination, sorting, variants and distinct models. Full score and error equivalence remain open.
- [Writes](../benchmarks/write.mjs). Both engines accepted four valid documents and reported one field error. Repeating the batch kept counts stable. Missing GET and DELETE returned 404. Term and ID lists included empty lists, duplicates and intersections.
- [Tickets and sensors](../benchmarks/dynamic.mjs). Both engines passed 15 queries without predefined mappings, including original JSON preservation, object updates and repeated or missing multi-get IDs.
- [Books](../benchmarks/client.cjs). Official JavaScript client 3.10.0 ran creation, existence checks, indexing, fetching, bulk PUT, searching, updates, deletes and counting with only a port change.
- [Load](../benchmarks/load.mjs). Three initial runs with 100,000 variants, concurrency 10 and 10,000 checks each produced zero errors and p95 between 3.22 and 23.44 ms. A later short-query run at concurrency 150 returned 2,500 correct responses and p95 of 37.37 ms. Ten sequential full-catalog counts of distinct codes by color were correct, with median 149.36 ms.

### Bounded queue experiment

On 14 December 2026 a release build used 100,000 synthetic variants per run, 100 warm-up queries and 2,500 measured short queries per row after the queue change. The earlier baseline used 10,000 requests at concurrency 10 and 2,500 at other levels. Run `node benchmarks/load.mjs 150 2500` and substitute the desired concurrency.

| Concurrency | Prior HTTP 429 | Errors after | p50 ms | p95 ms | p99 ms |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 10 | 0% | 0% | 1.94 | 2.80 | 3.69 |
| 25 | 0% | 0% | 1.70 | 3.90 | 4.87 |
| 50 | 3.92% | 0% | 3.58 | 7.66 | 10.82 |
| 100 | 21.20% | 0% | 8.57 | 14.05 | 22.13 |
| 150 | 23.80% | 0% | 13.85 | 28.11 | 31.88 |

Broad counts, concurrent writes, prolonged overload and comparisons against another engine require separate measurements.

## Broad scored disjunctions with small result pages

RustSearch main at `0e54d05` was built with the locked release profile on
a shared Apple Silicon Mac. On 14 December 2026 each run loaded a fresh
100,000-variant local index, warmed 20 requests and measured 300 sequential
HTTP requests. One term matches every product and a second matches only
100 variants. Each response must report 100,000 matches and return the
requested number of distinct positively scored hits from the rare series.
All 2,700 measured requests and 180 warm-ups passed.

| Hits | p50 ms | p95 ms | p99 ms | Successful requests/s |
| --- | --- | --- | --- | --- |
| 1 | 2.46 / 2.60 / 2.60 | 3.12 / 3.43 / 3.36 | 3.90 / 4.33 / 4.33 | 400.85 / 379.18 / 381.06 |
| 3 | 2.64 / 2.60 / 2.79 | 3.31 / 3.46 / 4.91 | 4.47 / 4.26 / 6.50 | 374.82 / 378.12 / 328.32 |
| 10 | 2.75 / 2.74 / 2.80 | 3.51 / 3.46 / 3.76 | 4.26 / 4.46 / 4.61 | 358.35 / 359.30 / 345.18 |

Each cell lists three runs in order. Run the new benchmark driver against
the release binary to repeat the measurement.

```sh
cargo build --release --locked -p rustsearch-server
for k in 1 3 10; do
  for run in 1 2 3; do
    RUSTSEARCH_TOP_K=$k node benchmarks/load.mjs 1 300
  done
done
```

This is a current latency baseline. It cannot isolate the cost of
cancellation, set a production capacity target or establish a performance
advantage over another engine. Repeat under controlled contention and
compare with an equivalent scorer before optimizing.

The [paired collector measurement](scored-disjunction.md) compares the native and cancellable paths directly without HTTP.
