# Assess one index through scoped HTTPS reads

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use `node tools/assess-https.mjs PORT INDEX CONFIG` against a trusted
local OpenSearch HTTPS endpoint. It reads a mapping and index settings
into memory, constructs the [offline inventory](assessment.md) and runs
the same assessment without writing the raw metadata to disk. The only
output is a redacted report or a fixed diagnostic.

```sh
node tools/assess-https.mjs 19263 inventory source-reader.json
```

Use Node.js 22.13 or newer on Linux or macOS with a dedicated reader.
Follow the [HTTPS export configuration](export.md) for a private,
operator-owned mode 0600 JSON file with exactly `username`, `password`
and `ca`. The latter contains a PEM certificate. The server certificate
must cover IP 127.0.0.1. Do not pass credentials as command arguments.
The port must be 1 through 65535. Use one physical index name matching
`[a-z0-9][a-z0-9_.-]{0,127}`. Keep the name and configuration stable
throughout both requests.

The tool sends only `GET /inventory/_mapping` and
`GET /inventory/_settings` for the example. It uses the supplied CA,
TLS 1.2 or newer and the literal loopback address. It never follows
redirects or requests global information. A successful response must
contain only the requested physical name and corresponding section.
An alias resolving to a different name or a multi-index response fails.
The tool does not read documents, stored scripts, plugins or roles.

## Coverage and exit status

The output follows `rustsearch-assessment-v1` with an additional
top-level `coverage` object. For example, a reader permitted to inspect
the mapping but denied settings gets this coverage fragment.

```json
{"coverage":{"mappings":"inspected","settings":"unknown_forbidden"}}
```

- **Exit 0** means both sections were inspected. Findings can still
  require migration work. Scripts and plugins remain unknown (`null`).
- **Exit 2** means one GET returned HTTP 403. The other confirmed the
  physical index. Denied settings produce `settings: null`. A denied
  mapping gives `fields: null` with empty type and analyzer counters.
  Neither indicates an observed absence of features.
- **Exit 1** produces no report. This includes two denials, where neither
  request confirms the physical name, as well as authentication failure,
  unknown indexes, network errors, oversized or malformed responses and
  any other unsuccessful request. No credentials or response bodies are
  included in the diagnostic.

Each GET allows ten seconds and up to 1 MiB of uncompressed UTF-8 JSON.
The parser limits nesting to 48 containers and 131,072 structural tokens
per response. The combined in-memory inventory must also satisfy the
[offline limits](assessment.md). The report is capped at 256 KiB.

Run `node benchmarks/assess-https.mjs` with an OpenSSL CLI supporting
`-addext`. It generates a temporary certificate and synthetic credentials,
compares full and partial results with the offline CLI, and checks
access denial, response limits, physical-name validation, redirects
and redaction on a loopback TLS fixture. It does not certify the scope
of a real account or discover metadata silently filtered by a server.

See the [isolated OpenSearch Security test](export-security.md) for a native example with separate allowed and denied indexes.
