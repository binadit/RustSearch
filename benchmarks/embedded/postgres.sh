# shellcheck shell=bash
# Sourced only by isolation.sh. Keep every cluster command independent of
# client service files, inherited connection variables and the user's home.
pg_private() {
  : "${scratch:?temporary directory required}"
  env -i PATH="$PATH" HOME="$scratch" LC_ALL=C PGCONNECT_TIMEOUT=3 \
    PGOPTIONS='-c statement_timeout=5000' "$@" 3>&- 4<&-
}

pg_start() {
  pg_private pg_ctl -D "$scratch/db" -l "$scratch/db.log" -w -t 20 \
    -o "-c listen_addresses='' -k $scratch -p 15432 -c unix_socket_permissions=0700 -c shared_buffers=16MB -c max_connections=12 -c max_parallel_workers=0" start >/dev/null
}

pg_stop() {
  if [[ -f $scratch/db/postmaster.pid ]]; then
    pg_private pg_ctl -D "$scratch/db" -w -t 20 -m fast stop >/dev/null
  fi
}

pg_query() {
  local role=$1
  shift
  pg_private psql -X -w -qAt -v ON_ERROR_STOP=1 -h "$scratch" -p 15432 -U "$role" -d postgres "$@"
}

pg_setup() {
  pg_private initdb -D "$scratch/db" --username=fixture --auth-local=trust \
    --auth-host=reject --encoding=UTF8 --locale=C >"$scratch/init.log"
  pg_start
  pg_query fixture <<'SQL'
CREATE TABLE passages (
  ruling text, section text, tenant text, access_level text, since_year text,
  until_year text, court text, areas text, decision_year text, content text,
  PRIMARY KEY (ruling,section)
);
\copy passages FROM 'benchmarks/embedded/passages.txt' WITH (DELIMITER '|')
CREATE ROLE reader LOGIN;
CREATE ROLE blocked LOGIN;
GRANT SELECT ON passages TO reader, blocked;
ALTER TABLE passages ENABLE ROW LEVEL SECURITY;
CREATE POLICY visible ON passages FOR SELECT TO reader
  USING (tenant = 'demo' AND access_level = 'public');
CREATE TABLE checks (step integer GENERATED ALWAYS AS IDENTITY, phase text UNIQUE NOT NULL);
SQL
}

pg_reader() {
  local result expected
  # Return the authorized rows and an independent COUNT(DISTINCT) oracle in
  # one read-only snapshot. An empty role must yield no buckets or rows.
  result=$(pg_query "$1" <<'SQL'
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
WITH hits AS (
  SELECT * FROM passages
  WHERE since_year <= '2025' AND until_year > '2025'
    AND 'harbor' = ANY(string_to_array(content, ' '))
), buckets AS (
  SELECT 'area.' || area AS label, count(DISTINCT ruling) AS n
    FROM hits, unnest(string_to_array(areas, ',')) area GROUP BY area
  UNION ALL
  SELECT 'court.' || court, count(DISTINCT ruling) FROM hits GROUP BY court
  UNION ALL
  SELECT 'year.' || decision_year, count(DISTINCT ruling) FROM hits GROUP BY decision_year
)
SELECT (SELECT count(*) FROM hits), coalesce(string_agg(label || '=' || n, ',' ORDER BY label), '') FROM buckets;
SELECT 'rows' || coalesce(string_agg(chr(9) || concat_ws('|', ruling, section, tenant, access_level,
  since_year, until_year, court, areas, decision_year, content), '' ORDER BY ruling, section), '')
  FROM passages;
COMMIT;
SQL
  )
  if [[ $1 == reader ]]; then
    expected='5|area.civil=2,area.trade=2,court.North=2,court.South=1,year.2020=2,year.2021=1'
  else
    expected='0|'
  fi
  [[ ${result%%$'\n'*} == "$expected" ]] || { echo "Unexpected counts for $1" >&2; return 1; }
  host_request "$1/$2" "${result#*$'\n'}" "$3"
}

pg_probe() {
  local phase=$1
  pg_query fixture -v phase="$phase" <<'SQL'
INSERT INTO checks(phase) VALUES (:'phase');
SQL
  [[ $(pg_query fixture -c "SELECT inet_server_addr() IS NULL AND current_setting('listen_addresses') = ''") == t ]]
  pg_reader reader "$phase" verified
  pg_reader blocked "$phase" empty
}

pg_verify() {
  local history
  history=$(pg_query fixture -c "SELECT string_agg(phase,',' ORDER BY step) FROM checks")
  [[ $history == 'baseline,stopped,restarted,storage-failure,failed-build,db-restart' ]]
  [[ $(pg_query fixture -c "SELECT count(*) FROM passages") == 10 ]]
  echo "Private PostgreSQL: six committed checkpoints, two roles and all facet checks passed."
}
