#!/usr/bin/env bash
set -euo pipefail
binary=${1:-target/debug/rustsearch}
work=$(mktemp -d)
primary=
standby=
cleanup() {
  for pid in "$standby" "$primary"; do
    if [[ -n $pid ]]; then kill -TERM "$pid" 2>/dev/null || true; wait "$pid" || true; fi
  done
  rm -rf "$work"
}
trap cleanup EXIT
host=127.0.0.1:$(node -e 'const s=require("net").createServer().listen(0,"127.0.0.1",()=>{console.log(s.address().port);s.close()})')
key=$(printf 'a%.0s' {1..64})
umask 077
echo "$key admin" >"$work/keys"
args=(--failover --data "$work/db" --bind "$host" --auth-file "$work/keys")
wait_for() {
  for _ in {1..100}; do
    if [[ -s "$2" ]] && grep -q "$1" "$2"; then return; fi
    kill -0 "$3" || return 1
    sleep .05
  done
  return 1
}
call() { curl --noproxy '*' -fsS --max-time 4 -H "Authorization: Bearer $key" -H 'Content-Type: application/json' "$@"; }
"$binary" "${args[@]}" >"$work/p" &
primary=$!
wait_for listening "$work/p" "$primary"
call -X PUT "http://$host/books/_doc/a" -d '{"title":"An atlas"}' >/dev/null
"$binary" "${args[@]}" >"$work/s" &
standby=$!
wait_for waiting "$work/s" "$standby"
if grep -q listening "$work/s"; then
  echo "Standby reported listening before takeover" >&2
  exit 1
else
  [[ $? == 1 ]]
fi
old_key=$key
key=$(printf 'b%.0s' {1..64})
echo "$key admin" >"$work/keys"
kill -KILL "$primary"
wait "$primary" 2>/dev/null || true
primary=
wait_for listening "$work/s" "$standby"
[[ $(curl -q --noproxy '*' -sS --max-time 4 -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $old_key" "http://$host/books/_count") == 401 ]]
call "http://$host/books/_source/a" | jq -e '.title=="An atlas"'
call -X PUT "http://$host/books/_doc/b" -d '{"title":"Recovered"}' >/dev/null
call "http://$host/books/_count" | jq -e '.count==2'
[[ $(curl --noproxy '*' -s -o /dev/null -w '%{http_code}' "http://$host/books/_count") == 401 ]]
kill -INT "$standby"
wait "$standby"
standby=
if "$binary" --data "$work/db" --bind "$host" 2>"$work/error"; then exit 1; fi
grep -q failover "$work/error"
echo 'Local process takeover passed'
