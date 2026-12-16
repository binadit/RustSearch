# Review extension dependencies for OpenSearch 3.9.0

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use this offline inventory to flag work before migration. Every extension
route in the [summary](extensions.tsv) needs review. We have no route parity
evidence for these extensions. A working document export from a secured
source does not reproduce the source security plugin.

## Check the baseline

Use Ruby 3.1+ and a local checkout of the OpenSearch API specification at
[1687111](https://github.com/opensearch-project/opensearch-api-specification/tree/1687111aaf6d3983811be203b021bfb3fbd814b6).
From the RustSearch repository root, run

```sh
spec=target/upstream
ruby docs/extensions.rb "$spec" --check
ruby benchmarks/extensions.rb "$spec"
printf '%s\n' 'POST /_plugins/_sql' 'GET /_plugins/_ism/explain' |
  ruby docs/extensions.rb "$spec" --select
```

The check pins the exact namespace files and compares all 783 method/path,
operation ID and added-version records with [routes.tsv](routes.tsv).
It rejects changed evidence on selected routes. The regression test also
changes two temporary copies to verify drift detection. Use `--tsv` to print
the generated summary. Review changes in the specification, evidence and
version rules together before updating the pin.

For selection supply 1 to 256 ASCII lines (64 KiB total), each an uppercase
method, one space and an exact path template from the route inventory. Omit
query strings and never submit logs, actual IDs, tokens or customer data.
The two example rows return `candidate` and `unknown`. Output uses input line
numbers. An unmatched row can be outside the chosen namespaces or absent
from the snapshot. All selections exit 2 for manual review. Invalid input
bounds and inventory drift exit 1. Only a successful check or generation
exits 0.

## Scope of the counts

Select a whole specification namespace when at least one path starts with
`/_plugins/` or `/_opendistro/`. This includes the other `/_ltr` paths.
Namespace names identify API groups. One deployment package may implement
several groups. Extensions exposed through query bodies, settings, other
prefixes or separate applications need a separate inventory. Examples are
custom analyzers, workload management, query insights and Dashboards.

For the 21 selected namespaces, all 388 method/path pairs are unverified.
The disjoint counts use operation-level metadata, with numeric components
and zero patch padding. Parameter or response changes need separate checks.

- 357 candidates have an added version at or before 3.9.0.
- One more is deprecated, the notification test GET. Review the POST form.
- Two future Security operations have an added version of 3.10. None have a
  removal version at or before the target.
- 28 lack an added version (17 ISM, 11 ML). Missing introduction dates or
  malformed version strings stay unknown.

## Evidence by family for the 3.9.0 baseline

This review compares one pinned OpenSearch API specification with the
RustSearch main checkout. The individual introduction dates below are
schema metadata. Other versions need their own review. The synthetic
examples use no installed OpenSearch extensions. The 388 extension
operations remain unverified. Local checks do not transfer source grants.

| Family | Reference and conversion | Tested output | Settings checked | Local rights checked |
| --- | --- | --- | --- | --- |
| Dashboards | Local shell only | Asset and overview HTTP responses | Static local configuration only | Reader gets shell, admin gets global overview |
| Saved views | Synthetic two-object export to JSON | Positive and negated filters select expected IDs | Reject unsupported time, sort and disabled filters | Reader denied second index |
| SQL | Restricted COUNT to JSON | Eight SQLite and local count comparisons | Index and keyword allowlist | Second index denied |
| PPL | Restricted count pipeline to JSON | Eight SQLite and local count comparisons | Commands, index and field allowlist | Second index denied |
| Reports | Local JSON row summary | Stable order, no partial report on failure | Named rows, single index | Existing second index denied |
| Logs and traces | Projected spans and logs to bulk records | Exact source and trace plus span lookup | UTC format and fixed mapping | Second index denied |
| Alerts | Local threshold replay | Trigger, suppression, recovery and unknown | Recovery threshold and filters | Denial cannot clear alarm |
| Anomaly detection | Local median and deviation rule | High, low, quiet and unknown | Window, minimum and multiplier | Denial yields unknown |
| Security Analytics | Three pinned response schemas | Metadata counts only | No detector or policy test | No plugin grant test |
| ML | One pinned prediction shape to vector | Synthetic ranking and refusals | Output name, model profile and dimensions | Index denial only, no model grant test |
| Custom plugins | Pinned node and plugin schemas | Version drift and missing names only | Version fields, no runtime settings | No plugin grant test |

For every row, installed source settings and effective source permissions
remain unknown. The local access event check in [access events](access-events.md)
covers HTTP outcomes only. It cannot establish detector or finding visibility.
Before retiring a dependency, run a permitted and denied case on the actual
source and target with a matched configuration. Keep unsupported functionality
on its existing service.

## Decide what to migrate

Record actual installed names and versions, enabled features, settings,
owners and effective grants per installation. Require representative input,
expected output, an authorized test and a denied test for each dependency.
Keep the original workflow available until the replacement passes review.

| Dependency | Review and conversion work |
| --- | --- |
| Dashboards, saved views and reports | Inventory saved objects, filters, time zones, tenants and schedules. Recreate required views, rendering and delivery separately. |
| SQL, PPL and data sources | Translate each query to supported JSON or keep its current engine. Compare ordering, nulls, joins and row access. |
| Logs, traces and observability | Verify ingestion, timestamps, retention, trace correlation and access to linked records. |
| Alerts, notifications and anomaly detection | Replay triggers and quiet periods offline. Verify deduplication, model state and delivery permissions before enabling destinations. |
| Security and security analytics | Review role mappings, field and document visibility, detectors and findings. The [source reader test](export-security.md) covers a narrow export scenario. |
| ML, vector search, neural search, learning to rank and workflows | Record model versions, connectors, dimensions and ranking fixtures. Check relevance and model access independently. |
| Index maintenance, replication, snapshots, rollups and transforms | Review schedules, policy transitions, retention, failure handling and recovery. Rehearse restore before cutover. |
| Custom and remaining extensions | Record dependencies including scripts, codecs and settings. Retain the source or design and validate a replacement per feature. |

The local [dashboard code](../server/src/dashboard.js) reads health, local node
version, index counts and mappings. It sends a JSON search to one selected
index, previews results and can copy the full response. With CLI authentication
the overview needs admin access. The UI provides no saved-object importer,
SQL/PPL console, report scheduler, alert manager or plugin runtime.
This inventory inspects source and specification metadata offline. It runs
no browser, plugin or live cluster test.

## Preview a saved search as a JSON request

On main, use Node 24+ with a private two-line NDJSON export. The helper
works offline. Supply the intended physical index name explicitly.

```sh
umask 077
node tools/saved-search.mjs tickets < private.ndjson
```

With this synthetic input the candidate selects open tickets.

```ndjson
{"type":"search","id":"s","references":[{"type":"index-pattern","id":"p","name":"kibanaSavedObjectMeta.searchSourceJSON.index"}],"attributes":{"title":"Open tickets","columns":["_source"],"sort":[],"kibanaSavedObjectMeta":{"searchSourceJSON":"{\"indexRefName\":\"kibanaSavedObjectMeta.searchSourceJSON.index\",\"query\":{\"language\":\"kuery\",\"query\":\"\"},\"filter\":[{\"query\":{\"term\":{\"state\":\"open\"}}}]}"}}}
{"type":"index-pattern","id":"p","references":[],"attributes":{"title":"tickets"}}
```

Exit 0 prints a candidate body with size 10. Treat it as sensitive. Verify
the target is the same physical index, each field is an exact keyword, and
the account may read full source. Compare matching IDs and counts under
equivalent access on both sides before using the JSON in the local dashboard.
Use scoped REST access if the dashboard would require broader rights.
The candidate omits display metadata and makes no ranking or sort guarantee.
External time controls, pinned filters, tenant permissions and session state
are outside the file. Do not use the candidate if any of them affect results.

The fixture permits one resolved index-pattern reference, an empty query
(kuery or lucene), full source, no explicit sort and either no filters
(match_all) or up to eight string terms on distinct simple fields.
One positive term keeps its original query shape. Multiple positive terms
become a single `bool.filter` array. Every positive term must match. For example, adding
`{"query":{"term":{"region":"north"}}}` to the example filter list selects
only open tickets in the north.

A filter can also carry exactly `"meta":{"disabled":false,"negate":true}`
to exclude a term with `bool.must_not`. Setting `negate` to false keeps
the term positive. Excluding north while requiring open also returns open
tickets without a region. At least one positive term must remain for a
nonempty list. The pattern must match the supplied name literally.
Time fields, disabled or incomplete metadata, all-negative lists,
extra objects, repeated fields or a ninth filter require manual review
(exit 2). Invalid arguments, malformed JSON in a recognized shape or input
above 1 MiB exit 1. Failures produce no request body. This synthetic check
does not certify exports from any Dashboards release or install saved views.

Run `node benchmarks/saved-search.mjs` for offline checks. The full suite
also checks individual and combined filters in both orders against four
temporary tickets, including a missing region. Use `node benchmarks/saved-search.mjs PORT SECOND_PORT`
on disposable loopback engines to compare the matching IDs.

Run `node benchmarks/saved-search.mjs --private target/debug/rustsearch`
to check local rights separately. The test creates two indexes with the
same document IDs. An index reader can load the dashboard shell and run
the positive and negated filters on the authorized index. The second
index and global index overview return HTTP 403. The admin can list both.
This tests HTTP access only. Browser behavior and the source installation's
tenant settings and role mappings still require independent review.

## Preview a SQL count as a JSON request

On main, use Node 24+ with one SQL statement on stdin. Name the intended
physical index and one to eight distinct, verified single-valued keyword
fields. This local helper neither executes SQL nor contacts either engine.

```sh
node tools/sql-count.mjs tickets state region <<'SQL'
SELECT COUNT(*) FROM tickets WHERE state = 'open' AND region = 'north';
SQL
```

Exit 0 prints a candidate. Treat output as sensitive because it contains
the filter values. Use only its `body` for `POST /tickets/_count` after
checking the returned `index`, the target mapping and the reader's rights.
Compare the response's `count` with the original SQL scalar.

```json
{"index":"tickets","body":{"query":{"bool":{"filter":[{"term":{"state":"open"}},{"term":{"region":"north"}}]}}}}
```

The converter requires uppercase SQL keywords and the literal `COUNT(*)`
form. A final semicolon is optional. Identifiers start with a lowercase
ASCII letter and contain up to 64 lowercase letters, digits or underscores.
Each field may occur once. Only positive string equalities joined by
`AND` are accepted. Single-quoted values permit up to 256 ASCII letters,
digits, spaces, dots, underscores or hyphens and must contain a non-space.
The converter preserves case and leading zeros. Missing or null fields
cannot satisfy an equality in this model.

Exit 1 indicates invalid arguments, invalid UTF-8 or input above 4 KiB.
Exit 2 requires manual review, including a different source index, an
unlisted field, no filter, comments, joins, grouping or trailing clauses.
Neither failure prints a candidate. This is a translation aid for known
queries. It cannot verify SQL validity, collation, field mappings,
row visibility or tenant filters. Exclude arrays, normalized keywords
and any source where a row does not correspond to one target document.

## Preview a PPL count

Use `--ppl` before the index name to translate one pipeline. Without
the flag the converter accepts only the SQL form above.

```sh
node tools/sql-count.mjs --ppl tickets state region <<'PPL'
source=tickets | where state = 'open' and region = 'north' | stats count()
PPL
```

This produces the same candidate as the SQL example. Only the lowercase
commands `source`, `where` and `stats count()` in that order are accepted.
Join positive equalities with `and` or `AND`. All SQL mode limits on input,
identifiers, literals and allowed keyword fields apply. Additional stages,
grouping, aliases, a count argument, a trailing semicolon or a different
index require manual review (exit 2). Invalid arguments, invalid UTF-8
or oversized input exit 1. Failures never emit a partial query.

Before use, compare the original PPL result and target count under
equivalent access. Check any filters normally supplied by a dashboard.
The converter sees only the provided text.

Run `node benchmarks/sql-count.mjs` for eight offline SQLite comparisons
against synthetic tickets, including absent regions and codes with leading
zeros. The fixture checks that each PPL candidate equals the corresponding
SQL candidate and evaluates its filters locally. It does not execute PPL
or certify an OpenSearch plugin version.

For a second comparison against an isolated RustSearch process, run
`node benchmarks/sql-count.mjs target/debug/rustsearch`. The test writes
the same rows into a fresh keyword index, repeats all eight counts for both modes with a
scoped reader and checks that another index returns 403.

## Rehearse a count alert locally

Use Node 24+ on main to test a fixed rule before migrating an alert.
This example runs entirely in memory. The supplied callback stands in
for a trusted reader. No message is sent.

```js
import {countAlert} from './tools/count-alert.mjs';

const sample = countAlert(
  {index:'tickets', fields:{state:'keyword'}},
  {state:'open'},
  {threshold:3, recoverAt:1}
);
const result = count => ({
  status:200, body:{count, _shards:{total:1, successful:1, failed:0}}
});
for (const reply of [result(3), null, result(2), result(1)]) {
  console.log((await sample(() => reply)).event);
}
```

This prints `trigger`, `unknown`, `suppressed` and `recovered`.
An inactive rule stays `quiet` below the threshold. It triggers once
at or above it. While active, further valid counts above the recovery
limit are suppressed. At or below that limit the alert clears and can
trigger again. Both settings must be nonnegative safe integers with
`recoverAt` strictly below `threshold`.

The helper fixes one target and one to eight exact keyword equalities
using the local search template. Each invocation passes the reader a
fresh `{index,body}` candidate for `POST /{index}/_count`. Use a scoped
reader, enforce a deadline, refuse redirects and verify target identity
and freshness separately. Supply only a parsed `{status,body}` result
in the exact local single-shard format shown above. A non-200 status,
incomplete result, thrown error or concurrent call gives `unknown` and
leaves the previous `active` flag unchanged. Treat unknown as a failed
observation even when active is false. A stalled callback blocks new
measurements until it settles.

The rule has no scheduler, persistent state, notification destination
or time-based throttle. Restarting forgets prior triggers. This test
does not establish compatibility with OpenSearch Alerting policies.
Run `node benchmarks/count-alert.mjs target/debug/rustsearch` for the
synthetic sequence and an isolated reader that gets HTTP 403 on a
second index without reporting a recovery.

## Rehearse linked logs and spans offline

Use Node 24+ on main to preview a **single authorized projection** from one
visibility scope. A log and its span must both be eligible for the same
destination readers. Correlation is by the pair of trace ID and span ID.
For example, this log precedes its span in the input.

```js
import {traceEvents} from './tools/trace-events.mjs';

const trace_id = '00000000000000000000000000000001';
const span_id = '000000000000000a';
const timestamp = '2024-02-29T15:00:00.001Z';
const common = {trace_id, span_id, timestamp};
const {mapping, ndjson, lookup} = traceEvents(Buffer.from(JSON.stringify([
  {...common, event_id:'002', kind:'log', message:'received items'},
  {...common, event_id:'001', kind:'span', message:'checkout'}
])));
const {index, body} = lookup('events', trace_id, span_id);
```

The function accepts a UTF-8 byte array up to 1 MiB containing a JSON
array of 1 to 100 records with exactly these six fields. Supply unique
event IDs of 1 to 64 ASCII characters starting with a letter or digit.
Remaining characters may also include dot, underscore, colon and hyphen.
Trace and span IDs require 32 and 16 lowercase hex digits respectively
and must be nonzero. Supply one span per pair and zero or more logs in
any order. Each message must contain non-whitespace and fit 4096 UTF-8
bytes. Timestamps must be valid UTC instants in 2000 through 2099 with
exactly three fractional digits and a trailing Z. Invalid input throws
before returning a batch.

Review the mapping object and sensitive NDJSON string locally. The
[import](import.md) format uses the event ID as document ID, maps
`timestamp` to the date field `@timestamp`, indexes messages as text and
keeps the other four fields as keywords. The lookup returns a candidate
for `POST /events/_search` with two exact filters and size 100. Verify
target rights, completeness, IDs and timestamps independently. Hit order
is unspecified. A larger target can have more matches than a page holds.

Run `node benchmarks/trace-events.mjs` to compare synthetic IDs and
linked records locally, including a reused span ID in another trace.
This evaluates filters in memory. Add the CLI binary path as the first
argument to bulk index the same three records in a disposable local process.
A reader scoped to that index checks both searches, stored sources and
a forbidden request for another index. This checks only local grants.
Projection from an OpenSearch Observability installation, timestamp
precision, parent relationships and plugin behavior need separate review.

## Prepare a local count report

On main, use Node 24+ with one idle physical index and a scoped reader.
The example uses a synthetic reader in memory.

```js
import {countReport} from './tools/count-report.mjs';

const report = countReport(
  {index:'tickets', fields:{state:'keyword'}},
  {open:{state:'open'}, closed:{state:'closed'}}
);
const result = await report(({body}) => ({
  status:200, body:{
    count:body.query.bool.filter[0].term.state === 'open' ? 2 : 1,
    _shards:{total:1, successful:1, failed:0}
  }
}));
console.log(JSON.stringify(result));
```

The example returns the following rows in ascending ASCII name order.

```json
{"index":"tickets","rows":[{"name":"closed","count":1},{"name":"open","count":2}]}
```

Name 1 to 32 rows using a lowercase ASCII letter followed by up to 63
lowercase letters, digits or underscores. Every row must supply a value
for each of the same 1 to 8 keyword fields. Each row counts documents
matching all its exact terms. Rows may overlap. Do not sum them blindly.

The report validates all rows before reading. It uses the count alert's
reader contract above, one request at a time. If any read fails, times
out in the callback, returns a denial or supplies an incomplete result,
the promise rejects with `Count report unavailable` and no rows.
Keep the callback private and write output only after success. Verify
recipient rights separately. Keep the index unchanged during collection
because these requests do not share a snapshot. Repeat the entire report
only after resolving the failure.

Run `node benchmarks/count-report.mjs target/debug/rustsearch` for repeated
counts, interrupted reports and a denied read on a second existing index.
This is a local JSON summary. Scheduling, delivery, rendering and migration
of OpenSearch Reporting definitions remain separate work.

## Replay an hourly count deviation

On main, use Node 24+ to compare a closed UTC hour with its preceding
hours. The example uses synthetic counts in chronological order.

```js
import {countDeviation} from './tools/count-deviation.mjs';

const scan = countDeviation(
  {index:'events', service:'checkout', hour:'2024-03-01T00:00:00Z'},
  {history:3, minimum:2, multiple:3}
);
const values = [4, 2, 3, 6];
const result = await scan(() => ({
  status:200, body:{
    count:values.shift(), _shards:{total:1, successful:1, failed:0}
  }
}));
console.log(result);
```

The previous three counts have median 3 and median absolute deviation
(MAD) 1. The observed 6 differs from 3 by at least the minimum of 2 and
at least 3 times the MAD, so the result is `high`. A count of 0 gives
`low` and 5 gives `quiet`. Both thresholds are inclusive. With zero
MAD the absolute minimum still applies. Use an odd history from 3 to 31
and positive safe integers for both thresholds.

For local replay, use one document per event with single-valued keyword
fields `service` and `utc_hour`. Materialize the start of each hour in
the exact UTC format above, without fractional seconds. Select a target
hour in 2000 through 2099. Use the count report reader contract above.
The function reads oldest first, up to 32 sequential counts. A failed
read, including HTTP 403, gives only `{event:'unknown'}`. A successful
count of zero cannot distinguish no traffic from missing ingestion.
Verify full coverage and a stable index for the entire interval before
interpreting the result. Inspect the same historical window under the
intended reader's rights when comparing migration outcomes.

Run `node benchmarks/count-deviation.mjs target/debug/rustsearch` for the
offline series and isolated reader check. This stateless rule provides
no native OpenSearch Anomaly Detection plugin compatibility. It imports
no trained model, handles no seasonality and sends no alerts.

## Preview one ML prediction as a vector

On main, use Node 24+ with a previously authorized HTTP response. This
offline adapter accepts a narrow subset of the pinned specification for
`POST /_plugins/_ml/models/{model_id}/_predict` (`ml.predict_model.0`,
added in 2.12). The fixture uses synthetic bytes.

```js
import {predictionVector} from './tools/prediction-vector.mjs';

const {profile, decode} = predictionVector(
  {model:'manuals', revision:'1', preprocessing:'plain', dimension:2},
  'embedding'
);
const bytes = Buffer.from(JSON.stringify({
  inference_results:[{output:[
    {name:'embedding', data_type:'FLOAT32', shape:[2], data:[1, 0]}
  ]}]
}));
const point = decode(200, bytes);
const mapping = {mappings:{properties:profile.properties}};
const query = profile.query(point, 2);
```

Pass a numeric HTTP 200 status and at most 128 KiB of UTF-8 JSON.
The adapter requires exactly the fields shown, one result and one
output. Choose a case-sensitive ASCII output name starting with a
letter and containing up to 64 letters, digits or underscores. The
shape must contain only the declared dimension (1 to 2048). Data
must contain that many numbers finite after float32 conversion.
Other types, binary buffers, multiple outputs, extra fields and
duplicate keys require separate review. Invalid responses throw
without returning coordinates.

Verify the model, revision, preprocessing, distance metric and access
rights independently before binding bytes to a [vector profile](vectors.md).
The response cannot prove which model produced it. Use the same profile
for indexed documents and queries. Keep response bytes and vectors private.

Run the following with the local specification checkout described above.

```sh
ruby docs/extensions.rb target/upstream --check
node benchmarks/prediction-vector.mjs target/upstream target/debug/rustsearch
```

The second command pins both `spec/namespaces/ml.yaml` and
`spec/schemas/ml._common.yaml` by SHA-256. It checks the synthetic
conversion and uses a private RustSearch reader to rank two points
and confirm HTTP 403 on a second index. Omit the binary for the
offline checks alone. No model or OpenSearch ML Commons plugin runs.
This provides no native route, inference, model grant or ranking parity
evidence.

## Inventory custom plugins one node at a time

Use Node 24+ with an authorized, redacted projection of one node from
`GET /_nodes` (`nodes.info.0`, added in 1.0). Keep the node's `version`
and its complete `plugins` list. Select the six plugin fields below,
plus `optional_extended_plugins` when reported. Exclude modules, settings,
host details, descriptions, class names and secrets. Never load a plugin
to build this inventory. The following projection is synthetic.

```js
import {pluginInventory} from './tools/plugin-inventory.mjs';

const inventory = pluginInventory(Buffer.from(JSON.stringify({
  version:'3.9.0',
  plugins:[{
    name:'local-analysis', version:'3.9.0.1', opensearch_version:'3.9.0',
    java_version:'21', has_native_controller:false,
    extended_plugins:['dictionary'], optional_extended_plugins:[]
  }]
})));
```

Here `missingExtensions` contains `dictionary`. Compare declared extensions
against names in this node's list only. A missing name requires checking
the projection, modules and package metadata. It does not prove a broken
installation. `targetMatches` checks literal equality of the declared
OpenSearch version and the node version. It cannot certify compatibility.
Every result requires review, even for an empty list.

| Node version | Interpretation of optional extensions |
| --- | --- |
| 1.x through 2.18.x | The pinned schema dates the field to 2.19. Earlier input carrying it requires a separate review and is rejected. |
| 2.19.0 through 3.9.0 | A supplied list is compared with local names. An omitted list remains unknown, with `missingOptional` set to null. |
| Outside the range | Reject the projection and inspect the relevant version's specification. |

Use canonical three-part numeric node versions and plugin targets
(major 1 to 3, minor and patch up to three digits). The 3.9.0 ceiling
applies to the node. Plugin names, extension names, plugin versions and
Java versions use 1 to 128 ASCII letters, digits, dots, underscores or
hyphens, starting with a letter or digit. The helper accepts at most
1 MiB of UTF-8 JSON, 128 unique plugins and 32 distinct names per
extension list. Invalid input throws without returning a partial report.

Repeat for each node and each rollout version. Compare plugin releases,
Java requirements and native controllers. Review enabled features,
configuration defaults, analyzers, scripts, dependent indexes and
effective permissions separately per release. The specification leaves
`NodeInfoSettingsPlugins` open-ended. Keep actual settings local and
check them against the exact package documentation. Rebuild and compare
representative results before replacing any dependency. Retain the old
path for unsupported behavior.

```sh
ruby docs/extensions.rb target/upstream --check
node benchmarks/plugin-inventory.mjs target/upstream
```

The test pins `spec/namespaces/nodes.yaml`, `spec/schemas/nodes.info.yaml`
and `spec/schemas/_common.yaml` by SHA-256. It checks a projection of
`NodeInfo.plugins` and `PluginStats` offline. It supplies no live node
inventory, plugin runtime, settings migration or authorization evidence.

## Review Security Analytics response metadata

Use the pinned local specification from the baseline above. Run these
checks offline with Ruby 3.1+.

```sh
ruby docs/extensions.rb target/upstream --check
ruby benchmarks/security-analytics.rb target/upstream
```

The second check pins the SHA-256 of `spec/namespaces/security_analytics.yaml`
and both `spec/schemas/security_analytics.{alerts,findings}.yaml` files.
It compares the three GET operations with the unverified entries in
`routes.tsv` and checks their JSON response envelopes for HTTP 200.
No records, credentials, settings or running services are needed.

| Component | Added in the pinned specification | Required response fields | Unsupported migration work |
| --- | --- | --- | --- |
| Alerts | 2.4 | `alerts` array and `total_alerts` integer | Alert retrieval, lifecycle state and delivery |
| Findings | 2.4 | `findings` array and `total_findings` integer | Finding retrieval, filters and record visibility |
| Finding correlations | 2.7 | `findings` array only | Correlation retrieval, scoring and ordering |

The synthetic version cutoffs count operations by introduction metadata.
At 2.3 the count is zero. At 2.4 and 2.6 it is two. At 2.7 and 3.9 it
is three. Only two envelopes require a total. A missing total on the
third gives no evidence of zero results or a complete page.

These counts describe one specification snapshot. They do not establish
historical response shapes, installed components or live behavior.
Keep the source workflow available. Review settings, ownership and
effective read rights separately for each installed version. This
inventory provides no Security Analytics plugin or detector support.
