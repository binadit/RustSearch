# Rotate local CLI bearer tokens

RustSearch is designed as an alternative to OpenSearch for local full-text search.

This procedure covers one standalone Unix CLI on main. The CLI loads
`--auth-file` at startup. Editing the file alone leaves the running grants
unchanged. Plan downtime for each restart. Coordinate every process separately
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
nor field-level permissions or external identity providers.
