#!/usr/bin/env bash
# Exercise a real server without accepting an existing address or touching user indexes.
set -euo pipefail
binary=${1:-target/debug/rustsearch}
work=$(mktemp -d)
pid=
cleanup() {
  if [[ -n $pid ]]; then kill -INT "$pid" 2>/dev/null || true; wait "$pid" || true; fi
  rm -rf "$work"
}
trap cleanup EXIT
umask 077
for role in admin read:tickets write:tickets; do
  key=$(openssl rand -hex 32)
  printf '%s %s\n' "$key" "$role" >>"$work/auth"
  printf 'Authorization: Bearer %s\n' "$key" >"$work/${role%%:*}"
done
unset key
"$binary" --bind 127.0.0.1:0 --data "$work/db" --auth-file "$work/auth" >"$work/address" &
pid=$!
for _ in {1..100}; do if [[ -s $work/address ]]; then break; fi; sleep .1; done
base=$(awk '{print $NF}' "$work/address")
[[ $base =~ ^http://127\.0\.0\.1:[0-9]+$ ]]
call() {
  local role=$1 method=$2 path=$3 status=$4
  shift 4
  local code
  code=$(curl -q --noproxy '*' -sS --max-time 10 -o "$work/body" -w '%{http_code}' \
    -H "@$work/$role" -H 'Content-Type: application/json' -X "$method" "$base$path" "$@")
  [[ $code == "$status" ]] || { echo "$method $path expected $status received $code" >&2; exit 1; }
}
call admin GET /_rustsearch/replication 200
jq -e '.role=="standalone"' "$work/body" >/dev/null
call write PUT /tickets/_create/a 201 -d '{"owner":{"team":"IT West"},"open":true,"subject":"Printer offline"}'
call write PUT /tickets/_create/a 409 -d '{"subject":"Ignore this replacement"}'
call read GET /tickets/_mapping 200
jq -e '.tickets.mappings.properties.owner.properties.team.fields.keyword.type=="keyword"' "$work/body" >/dev/null
query=$(awk '/^```json$/{record=1;next} record&&/^```$/{exit} record' "$(dirname "$0")/../AGENTS.md")
call read POST /tickets/_search 200 --data-binary "$query"
jq -e '.hits.total.value==1 and .hits.hits[0]._id=="a" and .hits.hits[0]._source.subject=="Printer offline"' "$work/body" >/dev/null
call read DELETE /tickets/_doc/a 403
call read GET /other/_mapping 403
echo "Agent contract passed."
