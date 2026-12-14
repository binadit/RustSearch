#!/usr/bin/env bash
# Disposable local MySQL only. No configured server, credentials or TCP listener.
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
[[ $# == 0 && $EUID != 0 ]] || { echo 'Run without arguments as a non-root user.' >&2; exit 1; }
unset MYSQL_PWD MYSQL_HOST MYSQL_HOME MYSQL_UNIX_PORT MYSQL_TCP_PORT MYSQL_TEST_LOGIN_FILE
tmp=$(mktemp -d /tmp/rustsearch-mysql.XXXXXXXX)
pid=
cleanup() {
  if [[ -n $pid ]]; then
    kill -TERM "$pid" 2>/dev/null || true
    wait "$pid" || true
  fi
  rm -rf "$tmp"
}
trap cleanup EXIT
trap 'exit 1' INT TERM
server=(mysqld --no-defaults --datadir="$tmp/mysql" --tmpdir="$tmp" --socket="$tmp/mysql.sock"
  --pid-file="$tmp/mysql.pid" --skip-networking --mysqlx=OFF --skip-log-bin
  --secure-file-priv=NULL --log-error="$tmp/mysql.log" --innodb-buffer-pool-size=32M)
if [[ -n ${MYSQL_BASEDIR:-} ]]; then server+=(--basedir="$MYSQL_BASEDIR"); fi
client=(mysql --no-defaults --no-login-paths --protocol=SOCKET --socket="$tmp/mysql.sock"
  --user=root --default-character-set=utf8mb4 --batch --raw --skip-column-names --quick)
"${server[@]}" --initialize-insecure || { tail -12 "$tmp/mysql.log" >&2; exit 1; }
"${server[@]}" &
pid=$!
for i in {1..300}; do
  if "${client[@]}" -e 'SELECT 1' >/dev/null 2>&1; then break; fi
  kill -0 "$pid" 2>/dev/null || { tail -12 "$tmp/mysql.log" >&2; exit 1; }
  sleep 0.1
done
[[ $("${client[@]}" -e 'SELECT @@skip_networking') == 1 ]]
"${client[@]}" <<'SQL'
CREATE DATABASE fixture CHARACTER SET utf8mb4;
CREATE TABLE fixture.products (
  sku VARCHAR(32) PRIMARY KEY,
  label TEXT,
  amount BIGINT NOT NULL,
  available BOOLEAN NOT NULL CHECK (available IN (0,1))
) ENGINE=InnoDB;
INSERT INTO fixture.products VALUES
  ('000043',NULL,-9223372036854775808,FALSE),
  ('000042',CONCAT('Café',CHAR(10,34,92)),9007199254740993,TRUE);
SQL
"${client[@]}" fixture < tools/mysql.sql > "$tmp/products.ndjson"
[[ $(wc -l < "$tmp/products.ndjson") -eq 4 ]]
bash benchmarks/sql-import.sh "$tmp"
