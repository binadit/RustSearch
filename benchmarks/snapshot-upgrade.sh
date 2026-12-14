#!/usr/bin/env bash
set -euo pipefail
binary=${1:-target/debug/rustsearch}
work=$(mktemp -d)
primary=
replica=
cleanup() {
  for pid in "$replica" "$primary"; do
    if [[ -n $pid ]]; then kill -INT "$pid" 2>/dev/null || true; wait "$pid" || true; fi
  done
  rm -rf "$work"
}
trap cleanup EXIT
endpoint() {
  for _ in {1..100}; do
    if [[ -s "$1" ]] && grep -q '^RustSearch listening on http://127.0.0.1:' "$1"; then awk '{print $NF}' "$1"; return; fi
    sleep .1
  done
  return 1
}
call() { curl --noproxy '*' -fsS --max-time 4 -H 'Content-Type: application/json' "$@"; }
old=${2:?Supply the trusted rs1 CLI as second argument}
start_writer() {
  "$1" --bind 127.0.0.1:0 --data "$work/main" --publish "$work/feed" >"$work/$2" &
  primary=$!
  p=$(endpoint "$work/$2")
}
await_version() {
  for _ in {1..100}; do
    if call "$r/books/_doc/a" 2>/dev/null | jq -e "._version==$1" >/dev/null; then return; fi
    sleep .1
  done
  return 1
}
start_writer "$old" old
call -X PUT "$p/books/_doc/a?version_type=external&version=88" -d '{"n":1}' >/dev/null
"$binary" --bind 127.0.0.1:0 --data "$work/reader" --follow "$work/feed" >"$work/r" &
replica=$!
r=$(endpoint "$work/r")
await_version 1
kill -INT "$primary"
wait "$primary"
primary=
cp "$work/feed/current.rsnap" "$work/legacy"
start_writer "$binary" new
await_version 88
call "$r/_rustsearch/replication" | jq -e '.error==false and (.generation|startswith("rs2-"))'
if "$old" --restore "$work/feed/current.rsnap" --data "$work/unsupported" 2>/dev/null; then exit 1; fi
[[ ! -e "$work/unsupported" ]]
"$binary" --restore "$work/legacy" --data "$work/legacy-copy"
echo 'Live reader upgraded from rs1 to rs2, old reader refused rs2, archived rs1 restored'
