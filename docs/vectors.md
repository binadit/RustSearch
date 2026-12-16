# Exact vector retrieval (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

RustSearch searches vectors supplied by the caller. Generate document and query
coordinates with the same model, preprocessing and version. Keep different
models in separate indexes. The published 0.2.0-beta.1 cannot open a vector
index. Upgrade readers before writing or restoring one, and keep an older
compatible copy for rollback.

## Example

Run against a fresh disposable local server. Create an explicit mapping before
writing vectors. Dynamic inference treats numeric arrays as ordinary values.

```sh
base=http://127.0.0.1:19264
curl -fsS -X PUT "$base/manuals" -H 'Content-Type: application/json' -d '{
  "mappings":{"properties":{
    "point":{"type":"knn_vector","dimension":3},
    "section":{"type":"keyword"},
    "title":{"type":"text"}
  }}
}'
curl -fsS -X PUT "$base/manuals/_doc/1" -H 'Content-Type: application/json' -d '{
  "title":"Replace the paper tray","section":"repair","point":[0.5,-0.25,1]
}'
curl -fsS -X POST "$base/manuals/_search" -H 'Content-Type: application/json' -d '{
  "size":5,
  "query":{"knn":{"point":{
    "vector":[0.5,0,1],"k":5,"filter":{"term":{"section":"repair"}}
  }}}
}'
```

The example returns document 1. Its squared Euclidean distance is 0.0625,
so its score is about 0.941176. Only matching documents with a vector compete
for the top k. A client-supplied filter is never an authorization boundary.

## Behavior and limits

- Map up to four top-level vector fields, each with a dimension from 1 through
  2048. Supply exactly that many numbers per vector. Coordinates are converted
  to finite float32 values for both indexing and retrieval. The original source
  stays available. A missing or null field has no vector. Multiple vectors in
  one field, nested paths and additional mapping options are rejected.
- Use GET or POST on `/{index}/_search` with a single top-level `knn` query.
  Supply one vector field and k from 1 through 100. Optionally add one
  `filter.term` on a keyword, long or boolean field. The only other body
  parameter is `size`, from zero through k, defaulting to the smaller of 10
  and k. The reported total is capped at k before applying size.
- One reader generation supplies both the fast-field coordinates and returned
  documents. Rank by ascending squared distance accumulated in float64, then
  by ascending document ID. The float32 score is `1 / (1 + squared_distance)`.
  Distinct distances can round to the same score. Keep the returned order.
- The scan visits at most 100,000 candidate slots in segments with a vector
  column, including pending deletions and missing values reached by the filter.
  At most 8,388,608 live coordinates are compared. For example, 2048 dimensions
  allow 4096 vectors. The page source budget is 16 MiB. Exceeding any limit
  fails the request with HTTP 400. Narrow the filter or use a smaller index.
  Reducing k alone does not reduce scan work.
- Updates, deletes and local reindex use the normal write path. Reindexing
  copies existing coordinates and mapping. To change the model or dimension,
  create a new mapped index and supply fresh vectors.

No approximate graph, cosine similarity, embeddings service,
script execution, aggregations on k-NN results or multi-search vector queries
are supported in this subset.

## Combine text with vectors

On main, use the RustSearch-specific `rustsearch_rrf` query on one physical index. This is a separate interface from OpenSearch search pipelines. For example, a reader might ask how to change the paper drawer while the manual calls it a paper tray. The application supplies the question vector. The lexical branch can also use a known product reference.

```json
{
  "size": 3,
  "query": {
    "rustsearch_rrf": {
      "text": {"title": "paper tray"},
      "knn": {"point": {"vector": [0.5, 0, 1], "k": 10, "filter": {"term": {"section": "repair"}}}}
    }
  }
}
```

The optional term filter inside `knn` applies to **both** branches. A text field requires all analyzed tokens. A keyword field matches the trimmed input as one term. Use a separate exact lookup to verify a reference since the vector branch may return other IDs. A document without a vector may rank through text alone.

The engine pins one reader, takes up to k hits per branch, then combines their ranks by document ID. A match at rank r (starting at 1) adds `1 / (60 + r)`. Equal scores break by ascending ID. Only final hits load source documents. The total counts the candidate union (at most 2k), even if size is zero. Size defaults to the smaller of k and 10 and cannot exceed k. The vector scan limits still apply. No aggregations, paging, pipelines or multi-search are supported for this query.

These tests use supplied coordinates and synthetic text. They verify fusion and filtering. They do not measure an embedding model's ability to recognize paraphrases.

## Reproduce the comparison

Use Node.js 22 or newer and isolated loopback servers. The probe creates
randomly named indexes and deletes its own fixtures. Run the strict check
against a build expected to support native vectors, then run the comparison.

```sh
node benchmarks/vectors.mjs --require-knn 19264
node benchmarks/vectors.mjs 19264 19263
```

The second command reports HTTP 400 rejections separately. A rejection gives
no native recall measurement. The test uses 64 seeded six-dimensional vectors,
eight queries, k = 5, and five scopes including a three-row group and an empty
group. JavaScript computes every distance independently. It checks ordered IDs,
unique hits, filter membership and recall against the available exact top k.
Empty groups must have zero hits and have no recall denominator.

On the local test build RustSearch returned all 144 expected neighbors and
matched all 40 ordered lists. The OpenSearch 3.9.0 reference had no k-NN
plugin and rejected native mappings and queries. A separate exhaustive
OpenSearch Painless script over six scalar columns matched the same 40 lists.
These fixtures check numerical retrieval only. Native OpenSearch comparison,
semantic quality and performance on realistic embedding workloads remain open.

## Keep model revisions separate

The optional Node.js helper on main derives a field name from the model,
immutable revision, preprocessing identifier and dimension. Store that
configuration alongside your encoder. Use a new revision or preprocessing
identifier whenever the weights, tokenizer, normalization or pooling change.

```js
import {vectorProfile} from './tools/vector-profile.mjs';

const profile = vectorProfile({
  model: 'manuals', revision: '2026-12-01', preprocessing: 'plain-v1', dimension: 2
});
const mapping = {mappings: {properties: {...profile.properties, title: {type: 'text'}}}};
const document = {title: 'Paper jam', ...profile.embed([1, 0])};
const request = profile.query(profile.embed([0.9, 0.1]), 2);
```

Use the mapping when creating a fresh strict index. Give each index only
one profile and write to the physical index. The helper uses a SHA-256
digest of a fixed JSON tuple for a stable, case-sensitive field name.
Use short ASCII identifiers starting with a letter or digit and containing
only letters, digits, dot, underscore, colon, slash or hyphen (128 characters
maximum). Keep the generated field with cached coordinates. The helper
rejects a differently tagged query. A strict index rejects writes to an
unknown vector field and rejects searches referencing an absent field.
A dynamic index or a document missing the field does not provide the
same protection. This convention cannot authenticate the origin of a raw
array or detect coordinates labeled with the wrong model.

A local `_reindex` copies existing vectors. To switch models, re-encode
the authoritative documents into a separate explicitly mapped index.
Verify coverage, exact references and nearest neighbors before moving
a read alias. Coordinate the query encoder switch. A stale query can
receive HTTP 400 during the handoff. Retain the old index and encoder,
and reconcile subsequent writes before rollback.

Run `node benchmarks/vector-profile.mjs PORT` against a disposable local
RustSearch instance. It uses two equal-dimensional synthetic spaces with
reversed nearest neighbors. It checks copy, stale field rejection, alias
switch and rollback without loading any external model.

### Combine a versioned query with a text match

The same helper can build a filtered k-NN or hybrid request on main:

```js
const encoded = profile.embed([1, 0]);
const filter = {section: 'repair'};
const neighbors = profile.query(encoded, 2, filter);
const combined = profile.hybrid(encoded, 2, {title: 'blocked sheet'}, filter);
```

Pass a single nonblank text value for the lexical branch. The optional
filter accepts one keyword string, safe integer or boolean. Field names
start with an ASCII letter and contain up to 64 ASCII letters, digits
or underscores. Both branches share the filter and the profile validates
the vector before returning a request. Apply authorization independently.

The profile probe supplies a synthetic vector for a question about a
blocked sheet and checks the nearest paper jam record. An exact keyword
reference can promote a different record in the fused ranking. The
probe verifies that reference with a separate term query, checks the
other candidates stay visible and verifies exclusion from both branches.
It tests the supplied coordinates, without evaluating an encoder.

### Optional prefix shortlist and full-vector reranking

For a separate approximate client path, store a prefix alongside the full
vector. Use this only with a model whose leading dimensions retain enough
information for your workload. The default exact query stays available.

```js
const projected = profile.project(1); // first coordinate of the 2D example
const mapping = {mappings: {properties: projected.properties}};
const source = projected.embed(profile.embed([1, 0]));
const {body, rerank} = projected.search(profile.embed([1, 0]), 5, 40);
// Send body to the mapped index's _search endpoint.
// Pass the complete parsed response from that request to rerank(response).
```

Choose a prefix width from 1 to dimension minus one. The two fields use two
of four vector slots. Always rewrite both together. The second and third
search arguments are the desired result count and the candidate budget
(up to 100). A fourth argument optionally supplies one filter as above.
The server scans the prefix exactly. The client sorts only those candidates
by full float32 squared L2 distance and UTF-8 ID, returning objects with
`id`, `distance` and `source`. It cannot recover omitted neighbors. Use a
trusted, authorized endpoint. Response validation cannot prove that a
server applied your filter. Both vectors travel back for every candidate.

Run `node benchmarks/vector-recall.mjs PORT` on a disposable RustSearch
server. Seed 1414 produces 512 synthetic 32-dimensional rows. Twelve
queries across five scopes include a three-document scope and an empty
one. The independent exhaustive calculation checks all 60 ordered exact
lists. Recall@10 below pools their 396 available neighbors. Empty scopes
must return no hits and contribute no denominator.

| First 16 coordinates, candidate budget | Recovered | Recall@10 |
| ---: | ---: | ---: |
| 10 | 153 | 38.64% |
| 40 | 300 | 75.76% |
| 100 | 381 | 96.21% |
| Full exact search | 396 | 100% |

These fixed-case measurements establish neither a speed advantage nor
a recall guarantee. There is no graph index or server-side ANN here.

### Verify references independently

Run `node benchmarks/vector-references.mjs PORT` against a disposable
RustSearch instance. This probe uses raw requests without the profile
helper. Three paraphrased questions have zero lexical hits against three
manual entries. Supplied coordinates bring the expected entry to the top
in all three cases. Across nine combinations of question vector and real
reference, fusion ranks the requested keyword first and a separate term
query verifies the exact ID.

For the absent code `P-410`, all three hybrid queries still return
candidates. All three exact term lookups return no hits. Report the
reference as unverified. In a changing index use the authoritative source
and check identity and revision before relying on a hit. Two independent
searches do not share a pinned reader.
