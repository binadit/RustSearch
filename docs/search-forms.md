# exists, total tracking, URL paging, string sorts and hit revisions (main only)

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Five request forms that OpenSearch clients send with a search work on
the current `main` checkout, on `POST` and `GET /{index}/_search` of one
physical index.

## exists

```json
{"query": {"bool": {"filter": [{"exists": {"field": "owner.team"}}],
                    "must_not": [{"exists": {"field": "closed_at"}}]}}}
```

A document matches when the field holds a value other than null.

- An empty string is a value. An empty list and null are not.
- Keyword, long, double, boolean and date fields. Text, object, nested and
  vector fields and unknown names return 400. For a text field, map a
  keyword copy of the value and ask for that.
- The score is 1. Under `filter` or `must_not` it adds nothing.
- Accepted in count, delete by query and inside a
  [bool in a bool](bool.md).
- A [boost](score-forms.md#boost) multiplies that score. A token with a filter grant gets 403.

## track_total_hits

RustSearch always counts every matching document. The option changes
only how the total is reported, never the hits or the work done.

| Value | hits.total |
| --- | --- |
| absent or `true` | `{"value": 120, "relation": "eq"}` |
| a count of 1 to 2147483647 that the total exceeds | `{"value": COUNT, "relation": "gte"}` |
| a count the total does not exceed | the exact value with `eq` |
| `false` | absent |

Give it in the body or as `?track_total_hits=`. With
`?rest_total_hits_as_int=true` the total is a bare integer. That form
needs an exact total, so combining it with `false` or a count returns
400.

Without the option OpenSearch stops counting at 10000 and reports
`gte`. RustSearch reports the exact total there. Send
`"track_total_hits": 10000` when a client depends on the capped form.

## size and from in the URL

`?size=20&from=40` pages like `size` and `from` in the body, within the
same window of 10000. An option given in the URL and in the body returns
400, where OpenSearch accepts the combination.

## Sort values on hits

A search sorted by one long, double, keyword or date field returns the
value it ordered each hit by as `"sort": [value]`. A date is given as
milliseconds since 1970. A document without a double, keyword or date
value has `null` and comes last in both directions.

## A sort given as a string

`"sort": "minutes"` and `"sort": ["minutes", "_id"]` sort ascending, like
`{"minutes": "asc"}`. The existing rules for sort fields and the `_id`
tie-breaker apply.

## version and seq_no_primary_term

```json
{"query": {"term": {"kind": "invoice"}}, "version": true, "seq_no_primary_term": true}
```

The first adds `_version` to every hit, the second `_seq_no` and
`_primary_term`. With that pair a client can
[guard a write](versions.md) to a hit without reading it again. The hit
can be older than the document, and the guarded write then answers 409.
Both also work in `_msearch` of one index and through a
[shard router](shards.md). A document from before revisions existed has no
pair until it is replaced. OpenSearch reports placeholder numbers for it.

## Limits

- Multi-index, data stream, vector and suggest searches accept none of
  the URL options and no `track_total_hits`.
- A token with a filter grant sends no URL options. It pages and tracks
  totals in the body.
- `version` and `seq_no_primary_term` belong in the body. Multi-index, data
  stream, vector, suggest and point-in-time searches refuse them, and a
  token with a filter or view grant gets 403.
- No `q`, `terminate_after`, `timeout`, `min_score`, `filter_path` or
  `pretty`.

## Evidence

`node benchmarks/search-forms.mjs target/debug/rustsearch` loads 240
generated rows, in which every optional field is absent, null or empty
on its own cycle, into a disposable loopback server.

- 17 `exists` queries on seven field types, their negations and one
  inside nested bools return exactly the IDs that the rows predict, from
  search and from count.
- Six values of `track_total_hits`, in the body and in the URL, give the
  expected total and the same hits.
- Six pages are equal whether `size` and `from` come from the body, the
  URL or one from each.
- String sorts return the same hits as their object forms.
- 360 hits from search and from multi-search per combination carry exactly
  the version and revision that a read by ID returns, or none.
- 52 requests are refused: malformed and repeated options, an option in
  both places, paging options on other routes and the filter grant's
  limits.

Thirteen deliberate defects in a scratch build each made the check fail.

Nested and vector fields in `exists` were not tried. They are refused by
the field lookup that every other clause uses.

Not compared with a running OpenSearch.
