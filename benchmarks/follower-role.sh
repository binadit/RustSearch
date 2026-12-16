#!/usr/bin/env bash
# A stopped snapshot follower must never become a writer by changing CLI flags.
set -euo pipefail
binary=${1:-target/debug/rustsearch}
umask 077
work=$(mktemp -d)
pid=
cleanup() {
  if [[ -n $pid ]]; then kill -TERM "$pid" 2>/dev/null || true; wait "$pid" || true; fi
  rm -rf "$work"
}
trap cleanup EXIT
host=127.0.0.1:$(node -e 'const s=require("net").createServer().listen(0,"127.0.0.1",()=>{console.log(s.address().port);s.close()})')
key=$(printf 'a%.0s' {1..64})
echo "$key admin" >"$work/keys"
launch() {
  : >"$work/out"
  "$binary" --bind "$host" --auth-file "$work/keys" --data "$@" >"$work/out" 2>"$work/err" &
  pid=$!
  for _ in {1..200}; do
    if grep -q '^RustSearch listening ' "$work/out" || ! kill -0 "$pid" 2>/dev/null; then return; fi
    sleep .05
  done
  echo 'Startup timed out' >&2
  exit 1
}
start() {
  launch "$@"
  grep -Fxq "RustSearch listening on http://$host" "$work/out"
}
stop() {
  kill -INT "$pid"
  wait "$pid"
  pid=
}
call() {
  curl -q --noproxy '*' -sS --max-time 10 -H "Authorization: Bearer $key" \
    -H 'Content-Type: application/json' "http://$host/books/_doc/a" "$@"
}
start "$work/main" --publish "$work/feed"
call -f -X PUT -d '{"stock":1}' | jq -e '.result=="created"' >/dev/null
start_reader() {
  start "$work/reader" --follow "$work/feed"
  call -f | jq -e '._source.stock==1 and ._version==1' >/dev/null
  [[ $(call -o /dev/null -w '%{http_code}' -X PUT -d '{"stock":9}') == 403 ]]
}
# Wait for the publisher to export the acknowledged write before stopping it.
for _ in {1..150}; do
  if grep -aq '"stock":1' "$work/feed/current.rsnap"; then break; fi
  sleep .1
done
stop
start_reader
stop
cp "$work/feed/current.rsnap" "$work/original"
reject() {
  launch "$work/reader" "$@"
  if grep -q '^RustSearch listening ' "$work/out"; then
    echo "Unexpected writer startup: ${1:-standalone}" >&2
    exit 1
  fi
  if wait "$pid"; then exit 1; fi
  pid=
  grep -iq follow "$work/err"
  [[ ! -e "$work/reader/.failover.json" ]]
  cmp "$work/original" "$work/feed/current.rsnap"
}
reject
reject --publish "$work/feed"
reject --failover
start_reader
stop
echo 'Follower stayed read-only across restarts and preserved the original feed'
