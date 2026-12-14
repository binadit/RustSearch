# RS-06 document version comparison

RustSearch is designed as an alternative to OpenSearch for local full-text search.

The [version probe](../benchmarks/versions.mjs) compares the write status, returned version, result or error type, and subsequent GET for each step. It uses the same fixed expectations for both servers. The default checks creation, replacement and the first deletion. Use `--full` to include immediate ID reuse, a repeated deletion and external versions.

Run against disposable unauthenticated loopback servers only. In this example RustSearch is on port 19264 and OpenSearch on 19263. Each invocation creates a new randomly named index on each server and removes it in a finally block.

```sh
node benchmarks/versions.mjs 19264 19263
node benchmarks/versions.mjs --full 19263
node benchmarks/versions.mjs --full 19264 19263
```

The extended comparison is a strict acceptance test. It emits one JSON line per difference on stderr, continues to the other server and exits nonzero if either differs. The expected and actual arrays contain status, version and result or error type. For bulk, status refers to the item when present. The script also checks HTTP 200 for the bulk envelope, the error flag, operation and item ID. Each bulk call contains one action, so the script can verify the stored state after every step.

## Observed results

| Scope | RustSearch 0.2.0-beta.1+main | OpenSearch 3.9.0 |
| --- | ---: | ---: |
| Baseline, both transports | 6/6 | 6/6 |
| Full internal sequence, including baseline | 14/14 | 14/14 |
| External and external_gte | 44/44 | 44/44 |
| Full comparison | 58/58 | 58/58 |

The numbers describe the tested main checkout. Both engines used the same explicit long mapping and fixed IDs. Each accepted index operation writes a different step number so an equal-version replay cannot look successful merely because the existing version is unchanged.

### Internal versions

Immediately index, replace, delete, recreate, delete, delete again and recreate the same ID. The HTTP or item status sequence was 201, 200, 200, 201, 200, 404, 201 on both servers.

| Server | Returned versions |
| --- | --- |
| OpenSearch | 1, 2, 3, 4, 5, 6, 7 |
| RustSearch before this change | 1, 2, 3, 1, 2, 1, 1 |
| RustSearch main | 1, 2, 3, 4, 5, 6, 7 |

A GET after deletion returned 404 on both servers. OpenSearch still advanced the internal version on the repeated delete. The reference index reported a default `index.gc_deletes` of 60 seconds. In a separate [expiry test](../benchmarks/expiry.mjs), both engines rejected an older event immediately and accepted it after 65 seconds. Reproduce with `node benchmarks/expiry.mjs 19264 19263`. RustSearch now retains the deleted version in the same commit as the deletion. Local restart and mapping expansion preserve its original expiry time.

### External versions

The single-document probe sends `version` and `version_type` in the query string on PUT and DELETE. Bulk sends both fields in the `index` or `delete` action metadata. At baab39b RustSearch rejected all 44 external requests. The following outcomes now match the reference on both transports.

| Operation and supplied version | external | external_gte |
| --- | --- | --- |
| Index 5 | 201 created | 201 created |
| Index 5 with different content | 409 conflict | 200 updated |
| Index 4 | 409 conflict | 409 conflict |
| Index 7 | 200 updated | 200 updated |
| Delete 6 | 409 conflict | 409 conflict |
| Delete 7 | 409 conflict | 200 deleted |
| Delete 8 | 200 deleted | 404 not_found |
| Repeat delete 8 | 409 conflict | 404 not_found |
| Index 7 after deletion | 409 conflict | 409 conflict |
| Index 8 after deletion | 409 conflict | 201 created |
| Index 9 | 201 created | 200 updated |

A successful external write returned the supplied version. Even an accepted delete that found no live document returned its version. Conflicts returned `version_conflict_engine_exception` and left the stored state unchanged. Equal-version replacement with `external_gte` can change the document, so use that mode only when the upstream event ordering permits it.

## Use an ordered source

For an event with a strictly increasing source version, use a stable ID.

```http
PUT /tickets/_doc/a?version=12&version_type=external
Content-Type: application/json

{"step":3}
```

The same condition works on DELETE. For bulk index or delete, include both fields with the ID on the action line. End every line with a newline.

```json
{"index":{"_id":"a","version":13,"version_type":"external"}}
{"step":4}
{"delete":{"_id":"b","version":8,"version_type":"external"}}
```

- Supply integers from 0 to 9223372036854775807 and preserve them exactly. JavaScript Number loses precision above 9007199254740991.
- Use the [revision pair](../benchmarks/revisions.mjs) for read-modify-write. Combining the pair with a source version fails. Auto IDs, create and partial update do not accept external versions.
- A stale item returns 409. Inspect each bulk result. An accepted DELETE on a missing document can return 404 and still advance its version. A missing index behaves differently.
- The local writer keeps deletion markers for 60 seconds by wall clock. An expired marker no longer blocks older events. Keep a durable source watermark if replay or delivery delays can exceed that window.
- At most 32,768 markers fit per index, subject to a 2 MiB limit on serialized commit metadata. Capacity exhaustion returns 429 before committing the batch. Retry with backoff. Each commit serializes the active history, so measure throughput with your deletion rate.
- Reindex and legacy rs1 snapshots copy live sources without preserving this history or their external versions. New [rs2 snapshots](replication.md) preserve both without extending the deadline. Reconcile ordering against your source before accepting further events on a copy. Do not mix unversioned writers with an externally sequenced stream.
