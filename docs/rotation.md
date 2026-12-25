# Rotate local CLI bearer tokens

RustSearch is designed as an alternative to OpenSearch for local full-text search.

This procedure covers one standalone Unix CLI on main. The CLI loads
`--auth-file` at startup. Editing the file alone leaves the running grants
unchanged. A Unix server on main can also [reload them](#reload-grants-without-a-restart)
without the restart below. Plan downtime for each restart. Coordinate every process separately
when using replication or failover. Never start without the flag as a fallback.

1. Keep a known-good private copy outside data directories and source control.
   Generate a unique 32-byte random secret per replacement and encode it as
   64 lowercase hex characters. Stage a regular file with mode `0600` in a
   private directory beside the active file. Include both sets with the same
   least-privilege grants, within 128 entries and 64 KiB. Transfer tokens via
   a secret manager. Keep them out of URLs, commands and logs.
2. Finish exports or plan to restart them. Atomically rename the staged file
   over the active file and restart the service with its original arguments.
   Confirm that both sets work and that unauthorized requests fail. Check
   a known document with a scoped reader and worker admission with a monitor.
   Move clients to the new tokens. If compromise is suspected, skip overlap
   and revoke immediately.
3. Before revocation, a failed migration can return to the last trusted file
   and matching client credentials with another restart. After revocation,
   recover only with a validated file excluding all retired tokens. If needed,
   issue fresh replacements. Keep the service stopped until grants are valid.
4. Remove the old entries by staged replacement and restart. Expect HTTP 401
   for retired credentials and 403 for valid readers attempting writes or
   cross-index reads. Check new credentials again. Start new exports from a
   known boundary. Old [PIT](pit.md) and [scroll](scroll.md) sessions disappear
   across restart even when a new admin occupies the old list position.

## Reload grants without a restart

On main under Unix, send SIGHUP to a server started with `--auth-file` or `--identity-file`. It reads both files again:

```sh
kill -HUP "$pid"
```

- Replace a file by renaming a complete private file over it, as in step 2. The server then prints `RustSearch reloaded its grants` on stderr. Wait for that line and test a removed token before you call it revoked.
- The new grants apply to every request that arrives afterwards. A request that already started keeps the grants it had.
- When one of the files would stop a start, the server prints `RustSearch kept its old grants` with the reason and changes nothing. **A token you meant to revoke then still works.**
- A kept token keeps its PIT and scroll sessions, on whatever line it now stands. Sessions of a removed token cannot be continued by any other token, nor by the same token when it returns later.
- An [audit file](audit-trail.md) gets a `reload` record before the change, with status 200, or 400 for a refused file. If it cannot be written, nothing changes.
- Authentication cannot be switched on or off this way, and the TLS certificate and audit key are not read again. A server without grant files stops on SIGHUP. `--failover` does not reload.
- Each member of a write group reloads on its own. Signal all of them.

`node benchmarks/reload.mjs target/debug/rustsearch` replaces the files of a running server four times and offers four invalid ones, while one caller keeps sending requests. It checks removed, moved, returned and changed tokens, their sessions, a rotated provider key and the audit records. Deliberate defects that numbered tokens by line, reused a number or left out the audit record each made it fail.

On main, a grant line may end with `name:LABEL`. The [audit file](audit-trail.md)
uses that label for the caller. It grants nothing.

## Rehearsal

Use a trusted local binary on Unix with Node.js 22.13 or newer.

```sh
cargo build --locked --release -p rustsearch-server
node benchmarks/rotation.mjs target/release/rustsearch
```

The probe starts its own loopback CLI with random ports, private synthetic
grants and two disposable indexes. It checks overlap, live file replacement,
revocation, session ownership and ordinal reuse, reader and monitor limits,
and recovery after empty, duplicate, malformed and incorrectly permissioned
files prevent startup. Each child has a 20-second deadline. This covers
standalone restarts only. No external service, proxy or identity provider
participates.

## Local reader isolation check

Run `node benchmarks/reader-isolation.mjs target/debug/rustsearch` with a local
CLI binary. The probe starts a temporary loopback server with fresh credentials
and two physical indexes sharing document IDs. It compares simultaneous reads
before and after adding a document to just one index. It checks hits, counts,
suggestion terms and frequencies, document reads, and missing-document errors.
Routed successes and 404s must return `Cache-Control: no-store`. Missing credentials
and a valid reader for the other index must produce empty 401 and 403 responses
respectively, also with `no-store`. It checks response headers and bodies for
the generated tokens. This local test covers neither intermediary cache behavior
nor external identity providers. The two narrower grants below are separate.

## Restrict one token to selected fields on a single document

On main, the Unix CLI accepts a standalone grant with the following
syntax after the token in the private file.

```text
source:items:one:label,amount
```

This allows exactly `GET /items/_source/one` without query parameters
or a body. The response is a JSON object containing only `label` and
`amount`. Both fields must exist at the top level and each value must
be a string, number, boolean or null. A missing field, array, object,
unknown document or unresolved physical index produces an empty 403.
Source selection occurs under the catalog read lock before serialization.
A successful response must carry an internal projection marker before
the CLI can release it. Storage errors can produce 503.

- Use one grant per token. Combining it with another grant is rejected
  at startup. Never distribute an ordinary read token alongside it.
- Use an existing physical index name. Aliases and data streams are
  unsupported. The document ID starts with an ASCII letter or digit and
  contains at most 128 ASCII letters, digits, dots, underscores or hyphens.
- List 1 to 16 distinct case-sensitive fields separated by commas.
  Each starts with an ASCII letter and contains up to 64 ASCII letters,
  digits or underscores. There is no wildcard or nested path syntax.
- The grant has no search, counts, suggestions, multi-get, write or
  other document access. It does not configure the embedded API, MCP
  adapter, external identity provider or OpenSearch Security plugin.

The grant binds names. Updates change what the reader receives. Reusing an
index name or ID can expose a replacement document. Revoke the grant before
reallocating a name, repurposing a field or changing ownership. Keep private
fields out of selected scalar values. This feature does not inspect their
contents. Restrict access to all writers and trust only local operators.
Grant changes need a [reload](#reload-grants-without-a-restart) or a restart. Older binaries reject this file syntax.

Run `node benchmarks/source-grant.mjs target/debug/rustsearch` on a
disposable local process to exercise the selection, denials, alias,
field shape changes and an unrestricted admin read.

## Restrict one token to documents with one field value

On main, the Unix CLI accepts a standalone grant with the following
syntax after the token in the private file.

```text
filter:tickets:team:west
```

This token may search and count in the physical index `tickets`, and
sees only documents whose `team` field holds exactly `west`. The server
adds that term condition to every query before it runs. The token's own
query can narrow the result and can never widen it.

- Allowed requests are GET or POST on `/tickets/_search` and
  `/tickets/_count` without URL parameters. A search body may contain
  `query`, `size`, `from`, `sort`, `_source`, `track_total_hits`,
  `search_after` and `aggs`. A count body may contain `query`.
- A query is `match_all`, `match`, `match_phrase`, `multi_match`, `term`,
  `terms`, `range` or one flat `bool` of those. With only `should`
  clauses, at least one must still match.
- Aggregations count the matching documents only. Allowed are `terms`,
  `histogram`, `date_histogram`, `min`, `max`, `sum`, `avg`, `stats` and
  `value_count`, a `cardinality` below `terms` and a `filter` with one
  `term`, with the options in the API contract. Pipelines, `composite`,
  `nested` and every other kind return 403.
- Documents can be read by ID with `GET /tickets/_doc/{id}`,
  `GET /tickets/_source/{id}` and `/tickets/_mget` with `{"ids":[...]}`.
  The server looks for the ID and the condition in one search. A document
  outside the grant gets the same reply as one that does not exist.
  Versions and revision numbers are left out, so this token cannot prepare
  a conditional write. `HEAD` and URL parameters return 403.
- Everything else returns an empty 403: suggestions,
  highlighting, collapse, vectors, prefix, wildcard, regexp and fuzzy
  queries, the `fuzziness` option, parent and nested queries, cursors,
  pipelines, compressed request bodies, multi-search, explain, mappings,
  statistics, analysis, writes, other indexes and all global routes. These either read beyond the matching
  documents or depend on terms in documents the token cannot see.
- Hits carry a null `_score` and `max_score`. A relevance score depends
  on how often a term occurs in the whole index.
- Use one grant per token. Combining it with another grant is rejected
  at startup. The field holds 1 to 64 ASCII letters, digits, dots or
  underscores and starts with a letter or digit. The value holds 1 to 64
  ASCII letters, digits, dots, underscores or hyphens.
- Map the field as `keyword`. On a text field the condition would match
  a single word of a longer value. The server does not check the mapping.
  An unmapped field matches nothing.

Run `node benchmarks/filtered-search.mjs target/debug/rustsearch` for the
isolation check. It starts one disposable loopback server with fresh
tokens for two teams. Each team asks in 12 ways, including queries that
name the other team, and gets only its own documents and counts. Words,
codes and IDs of other documents never match. 48 other requests are
refused. No response to a filtered token contains another team's text,
and identical requests from both teams return different results. Six
deliberate defects in the grant each make the check fail. Counts, sums and
distinct counts of both teams are compared as well. Each team also asks for
all 14 documents and a missing one by ID, and reads one document while it
moves between the teams. Of eight deliberate defects in these reads seven
make the check fail. The eighth, taking the source from a second read, leaves
a gap too short for this check to hit. The single search avoids it.

Limits that remain:

- Without an explicit sort, the order of hits still follows relevance
  and therefore whole-index term statistics. Sort explicitly when that
  matters.
- Response time and the 400 error for an invalid query are the same as
  for any reader and are not hidden.
- One exact value per token. No ranges or lists. With an
  [identity provider](identity.md#give-every-person-or-tenant-their-own-documents)
  the value can come from a claim of the token. The grant does not configure the
  embedded API, the MCP adapter or the OpenSearch Security plugin.
- A document whose field changes moves between tokens at the next
  refresh. Revoke a token by removing it and [reloading](#reload-grants-without-a-restart) or restarting.

### Show only selected fields to a filtered token

A filter grant takes an optional list of fields after it.

```text
filter:tickets:team:west fields:subject,opened,owner.name
```

The token sees the same documents as without the list. For those
documents it sees and names only the listed fields.

- Every hit keeps `_index`, `_id`, a null `_score`, its `sort` values and
  the listed parts of `_source`. A listed name keeps its whole value. An
  object on the way to a listed name keeps only what leads there, also
  inside arrays of objects. Asking for another field with `_source`
  returns the hit without it.
- A query may name only listed fields, their `.keyword` form and `_id`.
  `multi_match` needs an explicit `fields` list. A sort may also use
  `_score` and `_doc`. A request that names any other field returns an
  empty 403, in a `bool` clause and in an aggregation as well. A term or range query on a
  hidden field would tell its value by what matches, and a sort would
  return it.
- The field of the condition itself is hidden unless listed.
- The list holds 1 to 32 distinct names with the same characters as the
  condition's field. List leaf fields. A query on `owner.name` is refused
  when only `owner` is listed.
- Document IDs stay visible. Do not put hidden values in an ID.
- The server does not check the names against the mapping. A name that
  matches nothing shows nothing.

The isolation check above also runs a token with a field list. It gets
the five documents of its team with exactly the three listed fields,
finds them through listed fields only and is refused 17 requests that
name a hidden field in a query, a sort, an aggregation or a highlight.
None of its responses contains a hidden value. Nine deliberate defects in
the list each make this check or its unit test fail. A token with a view
grant gets all 14 documents with those three fields, by search and by ID,
and is refused 30 requests for hidden fields, other routes and the other
index.

### Show only selected fields of every document

A view grant shows all documents of one physical index with the listed fields only. The list is mandatory.

```text
view:tickets fields:subject,opened,owner.name
```

It allows `/tickets/_search` and `/tickets/_count` like a filter grant, with the same limits on queries, sorts and options and the same null scores. The rules for the list are those above. There is no condition on documents, so the token sees how many documents match and all their IDs. Use one grant per token.

The token can also read documents whose ID it knows, with `GET /tickets/_doc/{id}`, `GET /tickets/_source/{id}` and `/tickets/_mget` with `{"ids":[...]}`:

- Only the listed parts of the source come back. A document without any of them has an empty source.
- `_version`, `_seq_no` and `_primary_term` are left out. They would tell when a hidden field changed. Such a token cannot prepare a conditional write.
- URL parameters are refused, and so is `HEAD`: the length of the reply would tell the length of hidden fields.
- A filter grant has the same reads by ID, for its own documents only.

### Let a token change only the listed fields

An edit grant is a view grant that may also change the fields it shows.

```text
edit:tickets fields:subject,opened,owner.name
```

`POST /tickets/_update/{id}` with `{"doc":{"subject":"new","owner":{"name":"Ann"}}}` changes an existing document. Every other field stays as it is, also when somebody else changes it at the same moment. The rules for reading are those of the view grant.

- The body holds only `doc`, and `doc` holds only listed fields. Naming another field returns 403 and changes nothing. So do a script, an upsert, URL parameters and every other write, such as creating, replacing or deleting a document.
- The reply is `_index`, `_id` and `result`. A missing document returns 404.
- If the document holds a list or a plain value where the change expects an object, the change returns 400. Merging would replace that value together with fields that the token cannot see.
- There is no conditional write, because the token sees no revision. The last of two changes to the same field wins.
- Without a condition it can change the listed fields of every document whose ID it knows. Use one grant per token.
- List leaf fields. A listed object can be replaced as a whole.

The isolation check changes listed fields, sends nine changes that touch others and eleven other writes, and compares the stored document each time. Two writers change different fields of one document at once and both keep all their changes. Seven deliberate defects in this grant each make the check fail.

#### Change only documents with one field value

With a condition the token reads and changes only documents whose field holds one exact value. It combines the filter grant with the edit grant.

```text
edit:tickets:team:west fields:subject,opened,owner.name
```

- A change of any other document returns the same 404 as a missing document, also when the new value would not fit its field.
- The server checks the condition while it holds the write lock of the index. A document that moves to another team in the meantime is not changed.
- The list may not contain the field of the condition, a field above it or one below it. Otherwise the token could give its documents to somebody else. The server refuses to start with such a grant.
- Reads, counts and aggregations follow the rules of the filter grant with a list. The rules for the field and its value are the same as well.
- With an [identity provider](identity.md#give-every-person-or-tenant-their-own-documents) the value can come from a claim, as in `edit:tickets:tenant:${tenant-id} fields:subject`.

The isolation check compares the stored documents after changes to an own, a foreign and a teamless document. It also moves one document 80 times between two teams while two writers change it, and no change reaches the other team's version.

What a list does not hide:

- Whether a document exists and how many match.
- The order of hits without an explicit sort, as above.
- Values through other routes. A `read:INDEX` or `source:` grant on the
  same index is a separate token with its own limits.
