#!/usr/bin/env bash
# Explicit network opt-in. Test only the pinned public Linux release.
set -euo pipefail
[[ $# == 1 && $1 == --download && $(uname -s) == Linux && $EUID != 0 ]] || {
  echo 'Run as an unprivileged Linux user with --download' >&2
  exit 1
}
umask 077
work=$(mktemp -d /tmp/rustsearch-beta.XXXXXXXX)
pid=
stop() {
  if [[ -n $pid ]]; then
    kill -INT "$pid" 2>/dev/null || true
    wait "$pid" || return 1
    pid=
  fi
}
cleanup() {
  stop || true
  rm -rf "$work"
}
trap cleanup EXIT
cd "$work"
export HOME="$work/home" CURL_HOME="$work/home" XDG_CONFIG_HOME="$work/config"
unset RUSTSEARCH_BIN_DIR RUSTSEARCH_REPLACE XDG_DATA_HOME
mkdir "$HOME"
url=https://github.com/binadit/RustSearch/releases/download/v0.2.0-beta.3/install.sh
curl -qfsSL --max-time 45 --proto '=https' --proto-redir '=https' "$url" -o install.sh
echo '50aa114684e3dad977f110aca9ff23186091656f0176a8913cf927961eaf32cf  install.sh' | sha256sum -c -
timeout 120 sh install.sh
bin="$HOME/.local/bin/rustsearch"
licenses="$HOME/.local/share/rustsearch/licenses/0.2.0-beta.3"
[[ -s $licenses/LICENSE && -s $licenses/THIRD-PARTY-NOTICES.txt ]]
[[ $("$bin" --version) == 'rustsearch 0.2.0-beta.3' ]]
uname -sm
sha256sum "$bin" "$licenses/LICENSE" "$licenses/THIRD-PARTY-NOTICES.txt"
start() {
  : >listen
  "$bin" --bind 127.0.0.1:0 --data "$work/data" >listen &
  pid=$!
  for _ in {1..100}; do
    if [[ -s listen ]]; then break; fi
    kill -0 "$pid"
    sleep .1
  done
  read -r line <listen
  base=${line##* }
  [[ $base =~ ^http://127\.0\.0\.1:[0-9]+$ ]]
  request GET /healthz >/dev/null
}
request() {
  local method=$1 path=$2
  shift 2
  curl -qfsS --noproxy '*' --max-time 10 -H 'Content-Type: application/json' -X "$method" "$base$path" "$@"
}
verify() {
  request GET /tickets/_doc/a | jq -e '._source.code=="0001"' >/dev/null
  request POST /tickets/_search -d '{"query":{"term":{"code":"0001"}}}' |
    jq -e '.hits.total.value==1 and .hits.hits[0]._id=="a"' >/dev/null
}
start
request PUT /tickets -d '{"mappings":{"properties":{"code":{"type":"keyword"}}}}' >/dev/null
request PUT /tickets/_doc/a -d '{"code":"0001"}' >/dev/null
request PUT /tickets/_doc/b -d '{"code":"1"}' >/dev/null
verify
stop
start
verify
stop
echo 'Public Linux beta: install, notices, health, exact search and restart passed'
