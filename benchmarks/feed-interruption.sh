#!/usr/bin/env bash
# Simulate a stopped snapshot courier using two separate local directories.
set -euo pipefail
binary=${1:-target/debug/rustsearch}
umask 077
work=$(mktemp -d)
primary=
replica=
other=
cleanup() {
  for pid in "$other" "$replica" "$primary"; do
    if [[ -n $pid ]]; then kill -INT "$pid" 2>/dev/null || true; wait "$pid" || true; fi
  done
  rm -rf "$work"
}
trap cleanup EXIT
mkdir "$work/inbox"
key=$(printf 'a%.0s' {1..64})
echo "$key admin" >"$work/keys"
args=(--bind 127.0.0.1:0 --auth-file "$work/keys")
endpoint() {
  for _ in {1..150}; do
    if [[ -s $1 ]] && grep -q '^RustSearch listening on http://127.0.0.1:' "$1"; then
      awk '/^RustSearch listening / {print $NF}' "$1"
      return
    fi
    sleep .1
  done
  echo 'Missing startup signal' >&2
  return 1
}
call() {
  curl -q --noproxy '*' -sS --max-time 10 -H "Authorization: Bearer $key" \
    -H "Content-Type: ${probe_media:-application/json}" "$@"
}
snapshot=$work/outbox/current.rsnap
deliver() {
  mv "$work/inbox/next" "$work/inbox/current.rsnap"
}
published() {
  for _ in {1..150}; do
    cp "$snapshot" "$work/inbox/next"
    if grep -q "\"stock\":$1}" "$work/inbox/next" &&
      [[ $(head -n 1 "$work/inbox/next" | jq -r '.[0]') == "$(call -f "$p/_rustsearch/replication" |
        jq -er 'select(.role=="primary" and .error==false) | .generation')" ]]; then
      head -n 1 "$work/inbox/next" | jq -er '.[0]'
      return
    fi
    sleep .1
  done
  echo 'Missing publication' >&2
  return 1
}
status() {
  call -f "$r/_rustsearch/replication" |
    jq -e --arg g "$1" --argjson err "$2" '.role=="replica" and .generation==$g and .error==$err' >/dev/null
}
await_status() {
  for _ in {1..150}; do
    if status "$@"; then return; fi
    sleep .1
  done
  echo "Replica status did not converge: expected $1 error=$2" >&2
  call -f "$r/_rustsearch/replication" >&2
  return 1
}
stale() {
  call -f "$r/books/_doc/a" | jq -e '._source.stock==1 and ._version==8' >/dev/null
  call -f "$r/books/_doc/b" | jq -e '._source.stock==2' >/dev/null
}
refuse_write() {
  [[ $(call -o /dev/null -w '%{http_code}' "$@") == 403 ]]
}
block_writes() {
  refuse_write -X PUT "$r/books/_doc/a" -d '{"stock":7}'
  refuse_write -X POST "$r/books/_update/a" -d '{"doc":{"stock":7}}'
  refuse_write -X DELETE "$r/books/_doc/a"
  probe_media=application/x-ndjson refuse_write -X POST "$r/_bulk" \
    --data-binary $'{"delete":{"_index":"books","_id":"a"}}\n'
}
"$binary" "${args[@]}" --data "$work/main" --publish "$work/outbox" >"$work/p" &
primary=$!
p=$(endpoint "$work/p")
cp "$snapshot" "$work/empty"
# A different catalog must not publish into this live writer's outbox.
"$binary" "${args[@]}" --data "$work/other" --publish "$work/outbox" >"$work/o" 2>"$work/other.err" &
other=$!
for _ in {1..150}; do
  if ! kill -0 "$other" 2>/dev/null; then break; fi
  sleep .1
done
if kill -0 "$other" 2>/dev/null || wait "$other"; then exit 1; fi
other=
grep -q 'another publisher controls the feed' "$work/other.err"
if grep -q '^RustSearch listening ' "$work/o"; then exit 1; fi
cmp "$snapshot" "$work/empty"
call -f -X PUT "$p/books/_doc/b" -d '{"stock":2}' >/dev/null
call -f -X PUT "$p/books/_doc/a?version=8&version_type=external" -d '{"stock":1}' >/dev/null
initial=$(published 1)
deliver
"$binary" "${args[@]}" --data "$work/reader" --follow "$work/inbox" >"$work/r" 2>"$work/reader.err" &
replica=$!
r=$(endpoint "$work/r")
status "$initial" false
stale
call -f -X DELETE "$p/books/_doc/b" | jq -e '.result=="deleted"' >/dev/null
call -f -X PUT "$p/books/_doc/a?version=17&version_type=external" -d '{"stock":9}' >/dev/null
final=$(published 9)
[[ $initial != "$final" ]]
# A valid but frozen inbox has no read error despite the newer publication.
status "$initial" false
block_writes
stale
mv "$work/inbox/current.rsnap" "$work/held"
await_status "$initial" true
block_writes
stale
deliver
await_status "$final" false
block_writes
call -f "$r/books/_doc/a" | jq -e '._source.stock==9 and ._version==17' >/dev/null
[[ $(call -o /dev/null -w '%{http_code}' "$r/books/_doc/b") == 404 ]]
call -f "$r/books/_count" | jq -e '.count==1' >/dev/null
echo 'Exclusive publisher, frozen and missing inbox, 12 refused writes and catch-up with version 17 and delete passed'
