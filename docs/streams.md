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

## Compare

Run `node benchmarks/streams.mjs PORT [SECOND_PORT]` against disposable
loopback servers only. The probe creates a unique template and stream,
checks conflicts, timestamp rejection, bulk item errors, reads and mapping,
and removes its own resources on OpenSearch. The RustSearch fixtures remain
in the disposable catalog until the test harness removes its directory.
