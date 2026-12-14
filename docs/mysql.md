# Import an InnoDB snapshot from MySQL

RustSearch is designed as an alternative to OpenSearch for local full-text search.

[tools/mysql.sql](../tools/mysql.sql) exports one consistent snapshot to a
local NDJSON file. [tools/import.mjs](../tools/import.mjs) can resume indexing
that file. The SQL export itself restarts from the beginning after interruption.
This example does not stream changes or propagate later deletes.

## Source contract

Use MySQL 8.4 with a dedicated read-only account on an authorized local copy.
The example reads one InnoDB table named `products`:

| Column | MySQL | RustSearch |
| --- | --- | --- |
| sku | VARCHAR primary key with stable importer-compatible IDs | keyword, also the document ID |
| label | nullable UTF-8 TEXT | text or JSON null |
| amount | signed BIGINT in minor currency units | long |
| available | non-null BOOLEAN restricted to 0 and 1 | boolean |

Use one unique, non-null text key. Keep leading zeros in the database.
IDs must start with an ASCII letter or digit and use at most 512 ASCII
letters, digits, dots, underscores, colons or hyphens. Avoid concurrent DDL.
A long snapshot can delay InnoDB cleanup. Budget disk space and run on an
isolated copy if necessary.

## Export and load

Run from the checkout. Supply the authorized Unix socket and database name.
The MySQL client prompts for the read-only account's password. Do not put
secrets in scripts or command arguments.

```bash
set -euo pipefail
umask 077
work=$(mktemp -d)
printf 'Private directory: %s\n' "$work"
mysql --no-defaults --no-login-paths --protocol=SOCKET --socket="$MYSQL_SOCKET" \
  --user=exporter --password --database="$MYSQL_DATABASE" \
  --default-character-set=utf8mb4 --batch --raw --skip-column-names --quick \
  < tools/mysql.sql > "$work/products.partial"
test -s "$work/products.partial"
mv "$work/products.partial" "$work/products.ndjson"
printf '%s\n' '{"mappings":{"properties":{"sku":{"type":"keyword"},"label":{"type":"text"},"amount":{"type":"long"},"available":{"type":"boolean"}}}}' > "$work/mapping.json"
```

The query orders by SKU in a read-only repeatable-read transaction.
`JSON_OBJECT` escapes field values, including embedded newlines. The two
objects per row are separated by one LF. The client adds the second LF.
Keep `--raw` to avoid double escaping and `--quick` to stream rows. The
explicit JSON cast turns the two MySQL boolean values into true and false.
Any other value fails the export. Never concatenate untrusted input into
SQL. Review static column names, data types and mappings together.

For a new index on an authorized local RustSearch writer listening on port
19264, provide the admin token through the environment as described in
[the import guide](import.md). Keep the index name and directory for recovery.

```bash
index="products-$(node -p 'crypto.randomUUID()')"
printf 'New index: %s\n' "$index"
node tools/import.mjs 19264 "$index" "$work/products.ndjson" "$work/mapping.json" "$work/progress.sqlite"
```

Only after an import interruption, rerun the same command with `--resume`.
Keep the export and mapping unchanged. Never import a partial file. Each
action and source pair including delimiters must fit 1 MiB. Verify the count,
IDs and exact stored values against the snapshot before switching readers.

## Reproduce locally

Build with `cargo build --locked -p rustsearch-server`. As a non-root user
with matching MySQL 8.4 `mysqld` and `mysql` programs on PATH, run
`bash benchmarks/mysql.sh`. For a relocated installation set `MYSQL_BASEDIR`
to its installation prefix if needed.

The probe creates a private temporary data directory, disables MySQL TCP
and X Protocol, and connects only to its own Unix socket without client
defaults. The shared SQL probe starts an authenticated temporary RustSearch
process on loopback. It verifies import and resume, then compares both stored
documents, including NULL, leading zeros, accents, a newline, a double quote,
a backslash, booleans, 9007199254740993 and -9223372036854775808.
