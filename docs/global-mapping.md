# Inspect the local mapping inventory

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `GET /_mapping` or `GET /_mappings` for all physical indexes on the
local server. With CLI authentication, both global routes require an admin
token. An embedded application enforcing its own grants must mark scoped
requests with `ScopedGrant`.

For example, one index called `stock` with a keyword field returns

```json
{"stock":{"mappings":{"properties":{"sku":{"type":"keyword"}}}}}
```

The empty catalog returns `{}`. Each live stream backing index appears
under its physical name, including sealed generations until retirement.
Aliases and logical stream names do not add duplicate entries. The
inventory retains import markers in `mappings._meta.rustsearch_import_id`.
RustSearch describes stream fields, including `@timestamp`, and omits the
internal OpenSearch flag `_data_stream_timestamp`. Use the stream
administration routes to inspect membership.

For one exact physical name, [alias](aliases.md) or [stream](streams.md),
use `GET /stock/_mapping` or `GET /stock/_mappings`. Both accept a read
grant for the requested name and return all of its current physical
targets. Scoped HEAD requests check the same status without a response
body. Wildcards and comma lists are unsupported.

## Limits

Global requests accept GET only. Send no query options or request body.
The server rejects bodies over 1 KiB on the wire or after gzip inflation.
The global operation uses one worker without queuing. Busy servers can
return HTTP 429.

A request pins catalog membership for up to 32 live readers. Each mapping
is expanded and serialized separately. The combined JSON response must
fit in 4 MiB before compression. Failure to resolve a stream, read an
index or fit the response aborts the request without a partial inventory.
Cancellation is checked between readers. Schema changes can become visible
between reads. A follower reports its local snapshot.

## Compare

Run `node benchmarks/global-mapping.mjs RUST_PORT OPENSEARCH_PORT` on
disposable loopback servers. The probe checks both spellings, exact index
and alias resolution, two generations of one stream, and the difference
in stream metadata. It examines only its randomly named entries and
removes its own fixtures. RustSearch keeps retired stream data offline
in the disposable server directory.
