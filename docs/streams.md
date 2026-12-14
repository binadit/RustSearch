# Append events to one local data stream

This main-only feature is for a disposable standalone catalog. It supports
one generation. There is no HTTP deletion, retention, stream rollover,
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

3. With a read grant on the stream, send this query to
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
Use a stable event ID. A duplicate create returns HTTP 409. Reconcile
against your event log before retrying an ambiguous request. A POST to
`/{stream}/_doc` generates an ID, so a retry can append a duplicate.

Use create actions only in the stream's own bulk request. Inspect every
item, including when the overall HTTP status is 200. An invalid action
can reject the entire batch. Global bulk, updates, version overrides,
aliases and direct writes to the backing index are unsupported. The
stream keeps its original mapping across template changes and restarts.
Streams and ordinary indexes share the 32-index budget.

## Inspect stream statistics

On a standalone server, an administrator can use
`GET /_data_stream/_stats` or `GET /_data_stream/audit-events-today/_stats`.
Supply no body or query parameters. The named route accepts one concrete
stream name. An unknown name returns HTTP 404. A stream read or write
grant alone cannot access the statistics.

- `data_stream_count`, `backing_indices` and `_shards` describe the local
  readers included in the response. Each stream has one backing index.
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

The server samples one committed reader per stream. It obtains the date
maximum from the fast field, without scanning event sources. A global
request can observe different commit times across streams. The catalog
holds at most 32 streams and indexes combined. The statistics request
rejects more than 128 segments per stream. It checks for cancellation
between segments and rejects deleted records or missing timestamp
columns. A failed operation returns no partial totals.

## Compare

Run `node benchmarks/streams.mjs PORT [SECOND_PORT]` against disposable
loopback servers only. The probe creates a unique template and stream,
checks conflicts, timestamp rejection, bulk item errors, reads, mapping,
statistics before and after out-of-order events and internal byte totals,
and removes its own resources on OpenSearch. The RustSearch fixtures remain
in the disposable catalog until the test harness removes its directory.
