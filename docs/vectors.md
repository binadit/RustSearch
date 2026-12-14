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

No approximate graph, cosine similarity, embeddings service, hybrid ranking,
script execution, aggregations on k-NN results or multi-search vector queries
are supported in this subset.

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
