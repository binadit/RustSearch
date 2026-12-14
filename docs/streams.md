# Append events to one local data stream

RustSearch is designed as an alternative to OpenSearch for local full-text search.

This main-only feature is for a disposable standalone catalog. It supports
up to 16 generations per stream. There is no automatic retention,
failover, replication or downgrade in place. Keep the original events
outside RustSearch and use a separate data directory. To roll back, stop
the test process and reconnect to the previous untouched catalog. Older
builds cannot open the new catalog.

## Record events

1. Install the [stream template](stream-templates.md). Map every field,
   including `@timestamp` as `date`. With administrator access, send
   `PUT /_data_stream/audit-events-today` without a body. Check
   `GET /_data_stream/audit-events-today` for generation 1 and one backing
   index. Use `GET /_data_stream` for the local inventory. All three
   administrative endpoints reject options and bodies.
2. With a write grant on the logical stream, send this JSON to
   `PUT /audit-events-today/_create/event-17`.

   ```json
   {"@timestamp":"2026-03-19T13:45:00+01:00","actor":"service"}
   ```

3. Before rollover, with a read grant on the stream, send this query to
   `POST /audit-events-today/_search` or `POST /audit-events-today/_count`.

   ```json
   {"query":{"term":{"actor":"service"}}}
   ```

4. Inspect the returned source and ID. Hits and the mapping identify the
   physical backing index. Always use the logical name for requests.
   Local administrator inventory and document statistics count the backing
   index once.

## Write contract

Use one RFC3339 timestamp with a time zone within the date mapper's range.
The server checks the transformed document after the selected ingest
pipeline. Missing values, arrays and dates without a time are invalid.
Use a stable event ID. A duplicate create within the active generation returns HTTP 409.
The same ID can occur again after rollover. Reconcile
against your event log before retrying an ambiguous request. A POST to
`/{stream}/_doc` generates an ID, so a retry can append a duplicate.

Use create actions only in the stream's own bulk request. Inspect every
item, including when the overall HTTP status is 200. An invalid action
can reject the entire batch. Global bulk, updates, version overrides,
aliases and direct writes to the backing index are unsupported. The
stream keeps its original mapping across template changes and restarts.
Backing indexes and ordinary indexes share the 32-index budget.

## Roll over a standalone stream

Rollover changes which searches the stream accepts. Before the first
switch, check all clients against the following contract. Keep a backup
of the original catalog. Only a local Unix filesystem with durable
directory sync and atomic rename is supported.

- Use the logical name for every operation. Only the newest backing accepts
  events. A write racing a switch can return 409 or 503. Drain producers
  before switching. Reconcile ambiguous deliveries against the original
  event log before retrying, including bulk items.
- After rollover, use `match_all` or one
  [exact keyword term](multi-search.md) with an explicit long or
  `@timestamp` sort. Use a combined window of at most 1,000 for `from` and
  `size`, with 16 MiB of source data across the page. Timestamp sort keys
  are Unix milliseconds rounded down, including before 1970. ID and
  backing index break ties in ascending order. For example, on
  `POST /audit-events-today/_search` send

  ```json
  {"query":{"match_all":{}},"sort":[{"@timestamp":"desc"},{"_id":"asc"},{"_index":"asc"}]}
  ```

  To return only service events, replace the query with
  `{"term":{"actor":"service"}}` if `actor` is mapped as `keyword`.
  Matching events in older generations contribute to both the page
  and the exact total. Equal IDs in different generations remain distinct.

- Use `_count` for filtered counts over all generations. Mapping,
  document counts, inventory and stream statistics include every
  backing. A failed reader fails the request. Search pipelines, URL
  options, aggregations and scored search are unavailable on a rolled
  stream. Querying the latest backing alone is unsupported.

To preview as administrator, send
`POST /audit-events-today/_rollover?dry_run=true` without a body.
Check the returned `old_index` and `new_index` and compare the old name
with the final entry in `GET /_data_stream/audit-events-today`.
Send `POST /audit-events-today/_rollover` with an empty body or `{}`,
`X-RustSearch-Stream-Rollover: true` and `If-Match` set to the quoted
`index_uuid` of that final entry. Conditions, custom destination names
and changed template names or mappings are rejected. Reuse the original
UUID on retries. HTTP 412 means the active identity has changed or the
stream is gone. Inspect the inventory before issuing a new request.

The first rollover switches the manifest from format 1 to 2. Older
single-generation builds reject this directory. The physical root keeps
its original name. During publication the stream is briefly unavailable.
The server records a pending operation, syncs the new empty backing and
then atomically replaces the manifest. A sync failure cannot acknowledge
the switch and can leave the name unavailable until restart. Recovery
uses the manifest as the commit point. It checks the pending operation
and quarantines any matching unpublished empty backing under
`.interrupted-stream-*/payload`. Unexpected files, missing generations
or inconsistent metadata prevent startup. Preserve the full catalog,
including pending operations, when restoring a stopped service.

## Retire sealed generations

On standalone Unix catalogs, an administrator can explicitly
[preview and quarantine the oldest sealed generation](retention.md).
Initialization upgrades the manifest to format 3. Quarantine keeps files
on disk and preserves the numbering of all later generations.

## Inspect stream statistics

On a standalone server, an administrator can use
`GET /_data_stream/_stats` or `GET /_data_stream/audit-events-today/_stats`.
Supply no body or query parameters. The named route accepts one concrete
stream name. An unknown name returns HTTP 404. A stream read or write
grant alone cannot access the statistics.

- `data_stream_count`, `backing_indices` and `_shards` describe the local
  readers included in the response. A stream can have several backing indexes.
- Each `data_streams` entry contains `data_stream`, `backing_indices`,
  `store_size_bytes` and `maximum_timestamp`. The time is the highest
  indexed event time in Unix milliseconds. An older event arriving later
  cannot lower it. As observed on OpenSearch 3.9.0, empty streams and
  streams with only pre-1970 events both return zero.
- Byte counts come from Tantivy's reported segment components, including
  postings, term dictionaries, positions, field norms, fast fields and
  stored documents. Empty streams with no segments report zero bytes.
  Filesystem allocation, manifests, locks and staging files are excluded.
  `total_store_size_bytes` sums those per-stream values. The physical
  storage formats and byte counts differ from OpenSearch.

The server samples one committed reader per backing index. It obtains the date
maximum from the fast field, without scanning event sources. A global
request can observe different commit times across streams. The catalog
holds at most 32 backing and ordinary indexes combined. The statistics request
rejects more than 128 segments per backing index. It checks for cancellation
between segments and rejects deleted records or missing timestamp
columns. A failed operation returns no partial totals.

## Remove one stream

As an administrator, send `DELETE /_data_stream/audit-events-today` with
one literal name, no query parameters and no body. This leaves the template
in place. Ordinary index deletion cannot remove a stream. The response is
HTTP 200 with `{"acknowledged":true}` even when the stream is already gone.
This is idempotent while the name remains unused. A later unconditional
retry can delete a replacement with the same name.

After rollover the `If-Match` header is required. It is optional before the
first rollover. Read the final `index_uuid` in the named GET response’s
`data_streams[0].indices` array and send that
exact value as one quoted string, for example
`If-Match: "7b2c746fa8234be29881c65a4eab31cf"`. Reuse the original token
on every retry. A missing or replaced stream returns HTTP 412. Inspect
the catalog before deciding whether to target a different stream.

Pause producers and drain queued deliveries before reusing a name.
Writes check stream identity before ingest and again when resolving
their destination. New deliveries and requests still queued before that
first check can bind to the new stream. Removal serializes catalog
creation through writer shutdown, merge completion and filesystem sync.
The global index write lock drains active requests and reserves the name,
then releases before that disk work. There is no fixed time bound.
Unrelated index reads can proceed during shutdown. Active metadata
readers may cause HTTP 429. Lookups and complete inventories can return HTTP 503
while the name is reserved.

The server checks the backing manifest and atomically renames the backing
directory into an exclusively created `.retired-stream-<uuid>/payload`
inside the private catalog. Existing quarantine paths, even empty ones,
block removal. Only the server should modify this directory. A failed
writer drain or uncertain sync after rename leaves the name unavailable
until restart. Inspect disk state and verify the named GET after recovery
before resuming traffic.

Quarantine consumes disk space outside active statistics. There is no
automatic purge or secure erasure. Account for these files in backups
and retention policies. Keep them outside the active index namespace
during restores. An older backup can reintroduce a deleted stream, so
reconcile recorded deletions before serving a restored catalog.

## Compare

Run `node benchmarks/streams.mjs PORT [SECOND_PORT]` against disposable
loopback servers only. The probe creates a unique template and stream,
checks conflicts, timestamp rejection, bulk item errors, reads, mapping,
statistics before and after out-of-order events and internal byte totals,
deletion, repeated deletion, recreation, rollover and timestamp sorting. It removes its active stream
and template on both engines. RustSearch retains the retired files.

## Show the backing index in sorted results

For a stream with a mapped long field called `rank`, try this body on
`POST /events/_search` with read access to `events`.

```json
{"query":{"match_all":{}},"sort":[{"rank":"asc"},{"_id":"asc"},{"_index":"asc"}]}
```

The third sort value identifies the physical backing. Use the stream name
for requests. This form follows the [sorted page limits](multi-search.md)
and accepts no query parameters.
