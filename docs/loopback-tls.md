# Compare reader permissions over local TLS

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use this optional rehearsal on a trusted Unix development machine with
Node.js 24+, OpenSSL with `req -addext` and a locally built CLI.

```sh
cargo build --locked -p rustsearch-server
node benchmarks/tls-loopback.mjs target/debug/rustsearch
```

The test creates a temporary authority, a server certificate for
127.0.0.1 and a second unrelated authority. It uses ephemeral loopback
ports for the authenticated CLI and a separate Node.js TLS 1.3 listener.
It never installs a CA in the machine trust store. The client must reject
the unrelated authority. Temporary test keys and data are removed on exit.

The [adapter](../tools/tls-loopback.mjs) accepts only GET /healthz and
JSON POST requests to /tickets/_count and /tickets/_search in this test.
It forwards the caller's bearer credential to one fixed loopback port.
It issues no credentials and never follows a redirect. The test compares
status codes and results with direct HTTP for an administrator, a reader
of tickets, a reader of another index and an anonymous client. It also
checks write rejection, scope, URL options and a 64 KiB input limit.

The second hop remains plain HTTP on the same machine. The CLI must run
with its own authorization enabled. Trust the local machine and port
ownership throughout the test. This fixture provides no native TLS in
the Rust binary, client certificates, identity provider, field filtering
or document permissions. It is unsuitable for public traffic. Never
expose either listener outside the disposable environment.
