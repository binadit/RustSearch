# Verify an imported index against a local export

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use [tools/verify-export.mjs](../tools/verify-export.mjs) after importing
a [v1 export](export.md). Run Node.js 22.13 or newer on the same trusted
machine as the RustSearch CLI. The target must be an **exclusively managed,
quiescent physical index**. Verify an isolated copy or pause all writes,
index replacements, alias changes, restores and replication updates for
the entire check. Readers must already reflect the final committed data.

Start the trusted CLI with `--auth-file`. Provide a dedicated token with
only `read:inventory` for the example below. Inject the 64 lowercase hex
characters through `RUSTSEARCH_TOKEN`. Never pass a token on the command
line. The tool requires a token, but cannot inspect its privileges or
determine whether the operator enabled authentication. Use a private
local file and a trusted port. The tool sends the token and document IDs
over plain HTTP on 127.0.0.1. It follows no redirects and requests no
global, administrative or write routes.

```sh
node tools/verify-export.mjs 19264 inventory products.ndjson
```

The port must be 1 through 65535. Use one physical index name matching
`^[a-z0-9][a-z0-9_.-]{0,127}$`, excluding `healthz`. Aliases, wildcards,
multiple names and data streams are outside this check.

## How to interpret the result

- **Exit 0** means all IDs and sources matched and the live total agreed.
- **Exit 2** means the comparison finished with differences. The counters
  below show two changed documents and one replacement even though the
  counts agree.
- **Exit 1** means verification was incomplete. There are no partial
  counters. Check input integrity, target isolation, credentials, the
  running CLI version and limits before rerunning the whole check.

```json
{"expected":70,"target":70,"unchanged":67,"changed":2,"missing":1,"extra":1}
```

The first pass verifies the complete immutable export including each
source hash and the manifest before contacting the target. During a
second verified pass the tool checks the same ordered ID and source
digest sequence. It reads `GET /inventory/_stats/docs` before and after
that pass, requiring one successful shard, exactly the requested physical
name, consistent counts and no change in live total. Each
`POST /inventory/_mget` uses that same index and supplies only IDs. The
tool checks every response position, physical index, ID and found flag.
Errors, unexpected results and incomplete batches stop the comparison.

`missing` counts exported IDs absent on the target. `changed` counts
exported IDs with a different source. `extra` is the target live count
minus the number of exported IDs found. This relies on unique IDs in
both systems. It does not enumerate extra IDs. The report contains
counts only. Reconcile differences privately before switching traffic.

Source comparison ignores object field order and preserves array order,
JSON types, text and case. Numeric tokens are compared as exact decimal
values. For example, 1.2300e+4 equals 12300, while adjacent integers above
the JavaScript safe integer range stay distinct. A rounded stored value
can therefore appear as a difference. Input hashes still cover the exact
export encoding.

## Limits and evidence

The [export limits](export.md) apply, including at most 100,000 records,
256 MiB total and 1 MiB per line. Each batch contains up to 64 IDs with
at most 1 MiB of expected source bytes. Responses must be uncompressed
and fit 4 MiB each and 512 MiB combined. Each response permits up to
64 nested containers and 262,144 opening containers, JSON strings and
separators combined. Decimal tokens allow 1,024 characters including
up to seven characters for the signed exponent. Allow two minutes for
the verification with at most ten seconds per HTTP call. Synchronous
local operations can overrun the budget.

Count checks cannot detect a concurrent replacement that preserves the
total. There is no cross-request snapshot or write lock. This comparison
covers current IDs and source content only. Separately verify access
policies, change capture, deletions since export, mappings and queries.

Run `cargo build --locked -p rustsearch-server` and
`node benchmarks/verify-export.mjs` to reproduce. The test starts its
own authenticated CLI with independent grants and a synthetic dataset.
It checks multi-batch readback, neighboring large integers, array order,
same-count replacements, alias rejection and scoped access. A separate
loopback fixture simulates incomplete responses, duplicate keys, redirects,
a changed count and substitution of the export between passes.

## Two-snapshot transfer exercise

Build the debug CLI and run `node benchmarks/export.mjs 19263 --transfer`
against a disposable, unprotected OpenSearch instance on loopback. The
exercise creates its own synthetic source and removes it afterwards. It
pauses the first export after 128 records and refreshes the source after changing three records outside that page. It then verifies the original bytes on all remaining pages, opens a second PIT and imports the first of the two 258-record snapshots into a private temporary
RustSearch instance. A scoped reader checks that the first snapshot
matches, the second differs and the target still matches the first.
One ID disappeared, one arrived and one 64-bit value changed by one.
Counts alone cannot detect these changes.
