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
until_count() {
  for _ in {1..150}; do
    if call "$r/books/_count" 2>/dev/null | jq -e ".count == $1" >/dev/null; then return; fi
    sleep .1
  done
  return 1
}
"$binary" --bind 127.0.0.1:0 --data "$work/main" --publish "$work/feed" >"$work/p" &
primary=$!
p=$(endpoint "$work/p")
call -X PUT "$p/manuals" -d '{"mappings":{"properties":{"point":{"type":"knn_vector","dimension":2}}}}' >/dev/null
call -X PUT "$p/manuals/_doc/page" -d '{"point":[3,-2]}' >/dev/null
verify_vector() {
  call -X POST "$1/manuals/_search" -d '{"query":{"knn":{"point":{"vector":[3,-2],"k":1}}}}' |
    jq -e '.hits.hits[0] | ._id=="page" and ._score==1 and ._source.point==[3,-2]'
}
call -X PUT "$p/books/_doc/a" -d '{"title":"An atlas"}' >/dev/null
"$binary" --bind 127.0.0.1:0 --data "$work/reader" --follow "$work/feed" >"$work/r" &
replica=$!
r=$(endpoint "$work/r")
until_count 1
verify_vector "$r"
[[ $(curl -s -o /dev/null -w '%{http_code}' -X DELETE "$r/books") == 403 ]]
call -X PUT "$p/books/_doc/b?version=88&version_type=external" -d '{"title":"Travel","year":2024}' >/dev/null
until_count 2
call "$r/books/_doc/b" | jq -e '._version==88'
call "$r/books/_source/b" | jq -e '.year==2024'
# Global bulk must reject replica writes and publish primary commits.
batch=$'{"create":{"_index":"books","_id":"extra"}}\n{"title":"Index"}\n'
[[ $(curl --noproxy '*' -sS --max-time 4 -o /dev/null -w '%{http_code}' \
  -H 'Content-Type: application/x-ndjson' --data-binary "$batch" "$r/_bulk") == 403 ]]
curl --noproxy '*' -fsS --max-time 4 -H 'Content-Type: application/x-ndjson' --data-binary "$batch" "$p/_bulk" | jq -e '.items[0].create.status==201'
until_count 3
call "$r/books/_source/extra" | jq -e '.title=="Index"'
call -X DELETE "$p/books/_doc/extra" >/dev/null
call -X DELETE "$p/books/_doc/a" >/dev/null
until_count 1
kill -INT "$primary"
wait "$primary"
primary=
call "$r/books/_source/b" | jq -e '.title=="Travel"'
"$binary" --restore "$work/feed/current.rsnap" --data "$work/restored"
if "$binary" --restore "$work/feed/current.rsnap" --data "$work/restored" 2>/dev/null; then exit 1; fi
"$binary" --bind 127.0.0.1:0 --data "$work/restored" >"$work/restored.log" &
primary=$!
restored=$(endpoint "$work/restored.log")
verify_vector "$restored"
call "$restored/books/_doc/b" | jq -e '._version==88'
call "$restored/books/_source/b" | jq -e '.year==2024'
call -X PUT "$restored/books/_doc/c" -d '{"author":"John"}' | jq -e '.result=="created"'
echo broken >"$work/feed/current.rsnap"
sleep 2
call "$r/books/_source/b" | jq -e '.title=="Travel"'
call "$r/_rustsearch/replication" | jq -e '.role=="replica" and .error==true'
