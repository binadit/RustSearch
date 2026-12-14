#!/usr/bin/env bash
# No network listeners or existing databases. Run as a non-root user.
set -euo pipefail
umask 077
dir=$(mktemp -d /tmp/rs-postgres.XXXXXXXX)
cleanup() {
  if [[ -f "$dir/db/postmaster.pid" ]]; then
    pg_ctl -D "$dir/db" -m fast -w stop || return 1
  fi
  rm -rf "$dir"
}
trap cleanup EXIT
unset PGSERVICE PGHOSTADDR PGOPTIONS PGSERVICEFILE
initdb -D "$dir/db" --auth-local=trust --auth-host=reject --encoding=UTF8 --locale=C --username=fixture > "$dir/init.log"
pg_ctl -D "$dir/db" -l "$dir/server-pg.log" -o "-c listen_addresses='' -k $dir" -w start
sql=(psql -X -w -v ON_ERROR_STOP=1 -h "$dir" -U fixture -d postgres)
"${sql[@]}" <<'SQL'
CREATE TABLE public.products(sku text PRIMARY KEY, label text, amount bigint, available boolean);
INSERT INTO public.products VALUES
 ('000042','Café'||chr(10)||chr(34)||chr(92),9007199254740993,true),
 ('000043',NULL,-9223372036854775808,false);
SQL
PGCLIENTENCODING=UTF8 "${sql[@]}" -qAt -f tools/postgresql.sql > "$dir/products.ndjson"
bash benchmarks/sql-import.sh "$dir"
