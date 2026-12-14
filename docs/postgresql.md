# Import a PostgreSQL snapshot on main

RustSearch is designed as an alternative to OpenSearch for local full-text search.

Use the [read-only export](../tools/postgresql.sql) for a table named
`public.products` with a unique, non-null text key `sku`, a text `label`,
a bigint `amount` and a boolean `available`. Adapt the table and explicit
field list in a reviewed copy for your schema. Use a least-privilege
read-only account with permission to see just the intended rows. Row
security applies. Confirm the source role, count and a few representative
values before moving traffic.

From the checkout, configure the connection using your normal libpq
service and password file. Keep credentials out of arguments and logs.
Choose a fresh, exclusive target on a local RustSearch writer. Run with
Bash and Node.js 22.13 or newer.

```bash
set -euo pipefail
umask 077
work=$(mktemp -d)
index="products-$(node -p 'crypto.randomUUID()')"
printf '%s\n' "$work" "$index"
cat > "$work/mapping.json" <<'JSON'
{"mappings":{"properties":{"sku":{"type":"keyword"},"label":{"type":"text"},"amount":{"type":"long"},"available":{"type":"boolean"}}}}
JSON
PGCLIENTENCODING=UTF8 psql -X -w -v ON_ERROR_STOP=1 -qAt -f tools/postgresql.sql > "$work/export.part"
mv "$work/export.part" "$work/products.ndjson"
node tools/import.mjs 19264 "$index" "$work/products.ndjson" "$work/mapping.json" "$work/progress.sqlite"
```

The query writes two compact JSON lines per row from one repeatable-read
snapshot. PostgreSQL handles escaping, including embedded newlines.
Unaligned tuples-only output avoids a second layer of COPY escaping.
Keep the completed export unchanged. After interruption of the import,
repeat the Node command with `--resume` using the saved paths and name.
On export failure, discard the partial output and start a fresh snapshot.
Follow the [import limits and recovery rules](import.md).

Long reads can delay cleanup on the database. Budget space for sorting,
the export, checkpoint and new index. Changes after the snapshot, including
deletions, require a separate catch-up process before cutover.

For a new isolated example table, try the [transactional outbox](postgres-outbox.md). It starts empty and has its own destination. It cannot attach to this snapshot.

## Reproduce

Run `cargo build --locked -p rustsearch-server` followed by
`bash benchmarks/postgresql.sh` as a non-root user with PostgreSQL tools
on PATH. The test starts a new private Unix-socket cluster and a disposable
authenticated RustSearch process. It checks both sources after import
and resume, including null, UTF-8, quotes, line breaks, leading zeroes,
booleans and exact 64-bit values. Tested with PostgreSQL 16.15.
