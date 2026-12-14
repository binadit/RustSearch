# Search several named indexes in one request

RustSearch is designed as an alternative to OpenSearch for local full-text search.

On `main`, an administrator can use `POST /_msearch` or `GET /_msearch` to submit up to 32 independent searches. Each search targets exactly one index or single-target read alias. Results remain separate and follow request order. The published `0.2.0-beta.1` binary lacks this route.

## Format

Use `Content-Type: application/x-ndjson`. Write one header line followed by one ordinary search body line for each item. Include a newline after the last body. Prefer POST when a client cannot send a body with GET.

This example uses a private unauthenticated demo server with two existing ticket indexes.

```sh
curl -fsS http://127.0.0.1:19264/_msearch \
  -H 'Content-Type: application/x-ndjson' --data-binary @- <<'NDJSON'
{"index":"tickets-east"}
{"size":5,"query":{"term":{"open":true}}}
{"index":"tickets-west"}
{"size":5,"query":{"term":{"open":true}}}
NDJSON
```

The global header must contain only `index`, with one exact string value. Empty headers, arrays of names, comma-separated names and wildcard expressions are invalid. The endpoint accepts no URL query parameters.

## Choose the right authorization scope

- When the CLI uses an auth file, the global route requires admin. A missing token returns HTTP 401. A reader gets HTTP 403 even if its grants cover every index in the batch.
- For a scoped application, group requests by authorized name and send each group to `/{index}/_msearch`. Use `{}` as the header or repeat the exact URL name. A different target rejects the entire request with HTTP 403. Do not retry with admin credentials.
- Each distinct alias is resolved once per batch. If several searches use the same alias, they target the same physical index. Concurrent writes can still become visible between searches. The batch does not provide a shared document snapshot or a merged relevance ranking.

## Handle responses

Read `responses[i]` for the i-th pair and inspect every `status`, including on HTTP 200. A missing index yields an item with status 404 and `error.type` equal to `index_not_found_exception`. An execution error such as sorting on an unknown field can return an item with status 400. Other items can still succeed. Invalid framing, malformed JSON or an unsupported query shape rejects the whole batch with HTTP 400 before execution.

Limits are 1 to 32 pairs, 1 MiB per request and 16 MiB for the combined JSON response. If the batch exceeds a byte limit, reduce the number of items or the result size and retry. Each batch uses one execution slot. A detected disconnect can stop the [active scan](transport.md#active-search-cancellation) and skip later searches.

## Compare both methods locally

Run the [Node.js probe](../benchmarks/global-msearch.mjs) against a trusted CLI built from this checkout. Add an optional port for a disposable, unauthenticated OpenSearch server on loopback. Node.js 22.13 or later is sufficient. No npm dependencies are required.

```sh
cargo build --locked -p rustsearch-server
node benchmarks/global-msearch.mjs --private target/debug/rustsearch
node benchmarks/global-msearch.mjs --private target/debug/rustsearch 19263
```

The private mode starts RustSearch with temporary admin and read tokens in a private file, then tests authentication, invalid headers and scoped requests. The comparison ports receive no tokens. To use only already-running test servers, omit `--private` and the executable and pass their port numbers.

The probe creates two randomly named indexes per server, writes the same document ID with different sources and removes the indexes it created. For both HTTP methods, it checks five ordered responses with statuses 200, 404, 200, 400 and 200. It verifies the returned physical index, ID and source and distinguishes zero matches from a failed search. Only the private CLI receives deliberately ambiguous headers. The reference comparison uses OpenSearch 3.9.0.
