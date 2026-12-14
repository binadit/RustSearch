# Compare scoped reads across two local servers

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use this optional main-branch check for one corresponding pair of identities,
one physical index and a small set of known document IDs. It complements
the [offline permission inventory](compare-access.md). Both endpoints must
be trusted, under your control and listening on different ports at 127.0.0.1.
Use a disposable authenticated RustSearch target. The target uses plaintext
HTTP over loopback. Keep the data and access rules stable during the check.

## Prepare a comparison

Use Node.js 22.13 or newer on Linux or macOS. Verify the physical index
and expected documents independently on both sides. A server can refuse a
request before checking whether the resource exists. Avoid aliases, streams,
reverse proxies and external tunnels. Use scoped test accounts.

1. Prepare the [source HTTPS config](export.md) with a username, password
   and CA certificate for the local OpenSearch endpoint. Keep this private
   file at mode 0600. The certificate must cover 127.0.0.1.
2. Supply the matching RustSearch identity's 64-character lowercase hex
   bearer token via the private environment variable `RUSTSEARCH_TOKEN`.
   Use your secret manager. Keep secrets out of command arguments and logs.
3. Save a private scope file containing only the index and IDs. Both files
   must be regular files owned by your account. Set scope mode to 0600
   before writing it. Symlinks at either final path are refused.

```json
{"index":"inventory","ids":["sku-1","sku-2"]}
```

The index matches `[a-z0-9][a-z0-9_.-]{0,127}` excluding `healthz`.
Use 1 through 64 distinct IDs matching `[A-Za-z0-9][A-Za-z0-9_.-]{0,127}`.
The scope is limited to 1 MiB. Duplicate JSON keys and extra fields fail.

```sh
node tools/compare-reads.mjs 19263 19264 source-reader.json scope.json
```

The first port is the HTTPS source. The second is the RustSearch target.
Before sending the target token, the tool requires a 401 Bearer challenge
on an unauthenticated mapping read. This detects an open target. The
challenge does not establish server identity. The comparison uses only
`GET /inventory/_mapping` and `GET /inventory/_doc/{id}` on each side.

## Interpret the counts

```json
{"mapping":{"allowed":1,"denied":0,"gained":0,"lost":0},"documents":{"allowed":1,"denied":0,"gained":1,"lost":0}}
```

- **Exit 0.** All sampled decisions agree. Allowed and denied count matching
  pairs of decisions. Only HTTP 403 establishes a refusal.
- **Exit 2.** At least one decision differs. Gained counts a source refusal
  followed by target success. Lost counts the opposite transition.
- **Exit 1.** Invalid input, missing authentication, incomplete evidence
  or a failed request. There is no partial report. A 404 is inconclusive,
  even when both sides return it. The tool does not follow redirects.

Each successful read requires HTTP 200 and a validated JSON response.
The mapping must identify only the exact physical index. Each document
must name that index and requested ID and have `found: true` and a JSON
object in `_source`. A 200 response does **not** prove visibility of every
field. Different values, field masks and document filters outside the sample
can go undetected. The comparison does not infer general permissions, test
writes, or reconcile contents.

The tool reads responses in memory and emits counts or a fixed diagnostic.
It allows ten seconds per request, two minutes in total, 1 MiB per successful
body and 32 MiB across successful bodies. Compressed or malformed successes
are rejected. JSON permits 48 container levels and 131,072 structural tokens
per response.

## Local reproduction

Run `cargo build --locked -p rustsearch-server` then
`node benchmarks/compare-reads.mjs` with an OpenSSL CLI supporting
`-addext`. The test uses a synthetic loopback HTTPS source, temporary
credentials and a real disposable authenticated RustSearch CLI. The
benchmark seeds its own data. The comparison tool only issues GETs.

For a real OpenSearch Security source, see the [two-engine fixture](export-security.md#compare-effective-reads-on-both-engines).
