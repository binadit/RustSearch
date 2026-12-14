# Export one local OpenSearch snapshot

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use [tools/export.mjs](../tools/export.mjs) with **synthetic, non-sensitive
data** in a dedicated local OpenSearch 3.9.0 test instance. The tool reads
documents, opens a temporary point in time (PIT) and closes only its own
PIT. It does not refresh the source, write documents or change mappings.
Use Node.js 22.13 or newer with `JSON.rawJSON` and JSON parser source
contexts. Run in an operator-owned private local directory that supports
hard links. The output path must be new.

```sh
work=$(mktemp -d)
node tools/export.mjs 19263 synthetic-products "$work/products.ndjson"
```

For the three-argument fixture, the port must be a decimal number from 1 to 65535. HTTP is fixed to
127.0.0.1 with no redirects, proxy configuration or authentication.
This mode accepts no token and does not use `RUSTSEARCH_TOKEN`. Never
disable security on a shared server to use this fixture. Do not export
secrets. The **file includes IDs and full source documents**. Console
output is limited to the final manifest or a fixed failure message.

## Authenticated loopback source

Use a private working directory and an explicit HTTPS configuration for a
trusted, local, protected source. The existing three-argument command always
uses unauthenticated HTTP. Never omit the final two arguments after an error.

```sh
node tools/export.mjs 19443 inventory "$work/stock.ndjson" --https "$HOME/.config/rustsearch/source.json"
```

On Unix, prepare the configuration outside the repository in a directory
only you can access. Use a secret manager or private editor. The file must
be regular, owned by the current user, mode 0600, at most 64 KiB, with
exactly three JSON strings and no duplicate keys.

| Property | Value |
| --- | --- |
| username | Dedicated source user, 1 to 128 ASCII letters, digits, dots, underscores or hyphens |
| password | Nonempty password without control characters, up to 1,024 UTF-16 code units |
| ca | One trusted PEM certificate with JSON-escaped line breaks |

The client sends HTTP Basic credentials over verified TLS 1.2 or newer
to 127.0.0.1 only. The certificate must identify that IP address and chain
to the supplied trust anchor. No redirects, retries over HTTP or proxy
configuration are supported. Keep HTTP debugging disabled. Keep credentials
and the exported data private.

Grant access only to the intended physical index, including its mapping,
point-in-time creation and closure, and search. Confirm the account can see
the complete intended data. A successful response under a document or field
filter can hide records or values. Verify scope independently with allowed
and denied fixtures before an actual migration. A successful export alone
does not establish access equivalence.

Run `node benchmarks/export-https.mjs` with OpenSSL available to test a
temporary loopback HTTPS fixture. It checks certificate trust and IP identity,
authorization failures, redirect refusal, private files and redaction.
This fixture models HTTP responses and does not install a security plugin.

## What the snapshot covers

- Pass one physical index matching `^[a-z0-9][a-z0-9_-]{0,127}$`.
  The mapping response must identify only that name. Explicit `_source`
  configuration, including exclusions, is rejected. Keep the index name
  and mapping stable between preflight and PIT creation.
- The PIT captures searchable live documents. Refresh the fixture before
  starting if recent writes must be included. Changes made later, past
  deletions, routing, version history, aliases, settings, access rules and
  mapping definitions are outside this export. Assess configuration
  separately with the local metadata inventory.
- The server must allow sorting on `_id`. This can consume field data
  memory. Use a small isolated fixture. The exporter requests 128 records
  per page with `search_after` and a 30-second renewable PIT. It checks all
  shards, exact and stable hit totals, target name, cursor and strictly
  increasing ASCII IDs. It requires an empty final page, matching counts
  and successful PIT closure. A lost connection can leave the temporary
  context to expire on the server.

## Intermediate format rustsearch-export-v1

Every line is compact UTF-8 JSON followed by one LF byte. Document lines
have keys `_id`, `_source`, `sha256` in that order. IDs follow
`^[A-Za-z0-9][A-Za-z0-9._:-]{0,511}$`. Each source is an object. Its
SHA-256 covers only the compact source object bytes, including braces
and excluding the surrounding envelope and LF. All hashes use lowercase
hexadecimal.

The encoder uses JavaScript JSON.stringify key order and string escaping.
It preserves each original numeric token from the search response with
JSON.rawJSON, including 64-bit integers. Avoid parsing these numbers into
ordinary JavaScript numbers during verification. The tool rejects
duplicate object keys. It cannot recover numeric precision already lost
by an upstream system. Hashes describe this encoding. Reordered fields
or equivalent numeric spellings can produce different hashes.

The last line is an object with `format`, `count` and `sha256`, in that
order. Its digest covers all document lines in order **including their
LF bytes** and excludes the manifest. The same manifest is printed on
success. An empty index produces only this line.

```json
{"format":"rustsearch-export-v1","count":0,"sha256":"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"}
```

These hashes detect accidental changes. They provide no authentication.
The intermediate file is not a bulk request. The [importer](import.md)
requires alternating action and source lines plus an explicit mapping.

## Boundaries and failures

- Up to 100,000 documents, 783 search requests including the final empty
  page, 1 MiB per line including LF, 256 MiB total including the manifest.
- Each uncompressed HTTP response is limited to 8 MiB, 48 nested
  containers and 131,072 opening containers, JSON strings and separators
  combined. The PIT ID must be a bounded base64-style identifier.
- The network budget is two minutes with up to 15 seconds per request
  and a separate five seconds for PIT cleanup. Synchronous local disk
  operations may take longer.
- A private sibling file is created with mode 0600. The CLI synchronizes
  and closes the complete file before creating the final hard link.
  An existing target is never replaced. A failed transfer returns exit 1
  without publishing the partial file. A process kill can leave a private
  `.export-*` file. Never consume a temporary file. A failure during
  cleanup can leave an already complete final file. Directory durability
  after power loss is outside this test.

## Reproduce

Run `node benchmarks/export.mjs 19263` against a disposable local OpenSearch
3.9.0 instance. The benchmark creates a unique two-shard index, tests an
empty export, writes 259 synthetic documents, deletes one, verifies all
258 remaining records and hashes, and removes only its own test index.
A separate loopback fixture simulates redirects, partial responses,
malformed JSON, duplicate keys and IDs, shard errors, oversized records
and PIT cleanup failure. No credentials or external data are required.

See the [isolated Security plugin test](export-security.md) for a reproducible HTTPS export with a scoped reader and explicit checks for denied reads and writes.
