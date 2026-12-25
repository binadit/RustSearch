#!/usr/bin/env bash
# Run only disposable local processes. Never accept a server URL or an existing data path.
set -euo pipefail
cd "$(dirname "$0")/.."
binary="${CARGO_TARGET_DIR:-target}/debug/rustsearch"
[[ -x $binary ]] || { echo "Build rustsearch-server in the RustSearch workspace first." >&2; exit 1; }
postgres=false
if [[ $# == 1 && $1 == --postgres ]]; then
  [[ $EUID != 0 ]] || { echo 'Run the PostgreSQL fixture as a non-root user.' >&2; exit 1; }
  postgres=true
  # shellcheck source=benchmarks/embedded/postgres.sh
  source benchmarks/embedded/postgres.sh
elif [[ $# != 0 ]]; then
  echo 'Usage: bash benchmarks/isolation.sh [--postgres]' >&2
  exit 1
fi
# Keep the Unix socket path below the platform length limit.
scratch=$(mktemp -d /tmp/rs-isolation.XXXXXXXX)
control_pid=
host_pid=
trial_pid=
cleanup() {
  for child in "$trial_pid" "$control_pid" "$host_pid"; do
    if [[ -n $child ]]; then
      kill -KILL "$child" 2>/dev/null || true
      wait "$child" 2>/dev/null || true
    fi
  done
  if $postgres; then pg_stop || exit 1; fi
  rm -rf "$scratch"
}
trap cleanup EXIT
trap 'exit 1' INT TERM

# Pin the reusable module independently of workspace feature unification.
fixture=benchmarks/embedded
if command -v sha256sum >/dev/null; then
  sha256sum -c "$fixture/facets.sha256"
else
  shasum -a 256 -c "$fixture/facets.sha256"
fi
cargo metadata --offline --locked --format-version 1 --no-deps | jq -e '
  [.packages[] | {key:.name, value:([.dependencies[] | select(.kind==null) | .name] | sort)}] |
  from_entries == {
    "rustsearch-facets":[],
    "rustsearch-core":["getrandom","jiff","rustsearch-facets","serde","serde_json","tantivy","thiserror","time"],
    "rustsearch-server":["axum","crc32fast","flate2","getrandom","ring","rustls-pki-types","rustls-webpki","rustsearch-core","serde","serde_json","subtle","tempfile","tokio","tokio-rustls"]
  }' >/dev/null
# Keep the independent host and the broken replica outside the server build tree.
copy_workspace() {
  local root=$1
  mkdir -p "$root/$fixture/src" "$root/facets/src"
  cp facets/Cargo.toml "$root/facets/"
  cp facets/src/lib.rs "$root/facets/src/"
  cp "$fixture"/{Cargo.toml,Cargo.lock,passages.txt} "$root/$fixture/"
  cp "$fixture/src/main.rs" "$root/$fixture/src/"
}
copy_workspace "$scratch/host"
copy_workspace "$scratch/broken"
manifest=$scratch/host/$fixture/Cargo.toml
cargo metadata --offline --locked --format-version 1 --manifest-path "$manifest" |
  jq -e '([.packages[].name]|sort) == ["passage-probe","rustsearch-facets"] and
    (.resolve.nodes|length)==2 and all(.packages[]; .source==null)' >/dev/null
cargo build --offline --locked --manifest-path "$manifest" --target-dir "$scratch/host-target"
mkfifo "$scratch/requests" "$scratch/replies"
"$scratch/host-target/debug/passage-probe" <"$scratch/requests" >"$scratch/replies" &
host_pid=$!
exec 3>"$scratch/requests" 4<"$scratch/replies"
host_request() {
  local state micros
  printf '%s\n' "$2" >&3
  read -r -t 5 state micros <&4
  [[ $state == "$3" && $micros =~ ^[0-9]+$ ]]
  printf 'Embedded host %s: OK (%s us)\n' "$1" "$micros"
}
probe_host() {
  host_request "$1" probe ready
  if $postgres; then pg_probe "$1"; fi
}
if $postgres; then pg_setup; fi
probe_host baseline

limited_server() {
  # Only the background subshell receives these limits.
  exec 3>&- 4<&-
  ulimit -c 0
  ulimit -t 30
  ulimit -f "$2"
  if [[ $OSTYPE == linux* ]]; then
    ulimit -v 2097152
  fi
  export TOKIO_WORKER_THREADS=2 RAYON_NUM_THREADS=2
  exec "$binary" --bind 127.0.0.1:0 --data "$scratch/$1"
}

endpoint() {
  local line
  for _ in {1..100}; do
    if [[ -s $scratch/$1.log ]] && read -r line < "$scratch/$1.log" && [[ $line =~ ^RustSearch\ listening\ on\ (http://127\.0\.0\.1:[0-9]+)$ ]]; then
      echo "${BASH_REMATCH[1]}"
      return
    fi
    kill -0 "$2" 2>/dev/null || break
    sleep 0.1
  done
  cat "$scratch/$1.log" >&2
  return 1
}

request() {
  local rss
  rss=$(ps -o rss= -p "$1")
  ((rss > 0 && rss < 524288)) || { echo "RSS outside test limits" >&2; return 1; }
  shift
  curl -q --noproxy '*' -fsS --max-time 5 -H 'Content-Type: application/json' "$@"
}
seed() {
  request "$1" -X PUT "$2/shoes" -d '{"mappings":{"properties":{"ean":{"type":"keyword"}}}}' |
    jq -e '.acknowledged' >/dev/null
  request "$1" -X PUT "$2/shoes/_doc/1" -d "{\"ean\":\"$3\"}" |
    jq -e '._id=="1"' >/dev/null
}
verify() {
  request "$1" "$2/shoes/_search" -d '{"query":{"match_all":{}}}' |
    jq -e --arg ean "$3" '.hits.total.value==1 and .hits.hits[0]._source.ean==$ean' >/dev/null
}

limited_server control 65536 >"$scratch/control.log" 2>&1 &
control_pid=$!
control=$(endpoint control "$control_pid")
seed "$control_pid" "$control" 00001
limited_server trial 65536 >"$scratch/trial.log" 2>&1 &
trial_pid=$!
trial=$(endpoint trial "$trial_pid")
[[ $trial != "$control" ]]
seed "$trial_pid" "$trial" 00002
verify "$trial_pid" "$trial" 00002
verify "$control_pid" "$control" 00001
# First prove that the exact same schema fits with the normal limits.
payload=$(jq -nc '{mappings:{properties:[range(80)|{key:("field"+tostring),value:{type:"keyword"}}]|from_entries}}')
request "$trial_pid" -X PUT "$trial/wide" -d "$payload" | jq -e '.acknowledged' >/dev/null
kill -KILL "$trial_pid"
trial_exit=0
wait "$trial_pid" 2>/dev/null || trial_exit=$?
[[ $trial_exit == 137 ]]
trial_pid=
probe_host stopped
verify "$control_pid" "$control" 00001

# Reopen the killed process's own directory and check the acknowledged write.
: >"$scratch/trial.log"
limited_server trial 65536 >"$scratch/trial.log" 2>&1 &
trial_pid=$!
trial=$(endpoint trial "$trial_pid")
verify "$trial_pid" "$trial" 00002
verify "$control_pid" "$control" 00001
probe_host restarted
kill -INT "$trial_pid"
wait "$trial_pid"
trial_pid=

# A tiny per-file limit fails a write without filling the host filesystem.
limited_server limited 1 >"$scratch/limited.log" 2>&1 &
trial_pid=$!
trial=$(endpoint limited "$trial_pid")
status=$(curl -q --noproxy '*' -s --max-time 5 -o "$scratch/result" -w '%{http_code}' \
  -X PUT "$trial/wide" -H 'Content-Type: application/json' -d "$payload") || {
    # With default SIGXFSZ handling the OS terminates the child on the failed write.
    for _ in {1..20}; do
      kill -0 "$trial_pid" 2>/dev/null || break
      sleep 0.05
    done
    if kill -0 "$trial_pid" 2>/dev/null; then exit 1; fi
    trial_exit=0
    wait "$trial_pid" 2>/dev/null || trial_exit=$?
    [[ $trial_exit == "$((128 + $(kill -l XFSZ)))" ]]
    trial_pid=
  }
[[ $status == 5?? || ( $status == 000 && -z $trial_pid ) ]] || {
  cat "$scratch/result" >&2
  echo "Expected a storage failure, got HTTP $status" >&2
  exit 1
}
verify "$control_pid" "$control" 00001
probe_host storage-failure
# Require the intended compiler error in a separate Cargo workspace.
printf '\ncompile_error!("isolated build failure");\n' >>"$scratch/broken/$fixture/src/main.rs"
if cargo build --offline --locked --workspace --manifest-path "$scratch/broken/$fixture/Cargo.toml" \
  --target-dir "$scratch/broken-target" >"$scratch/compiler.log" 2>&1; then
  exit 1
fi
grep -q '^error: isolated build failure' "$scratch/compiler.log"
verify "$control_pid" "$control" 00001
probe_host failed-build
if $postgres; then
  pg_stop
  pg_start
  probe_host db-restart
  pg_verify
  verify "$control_pid" "$control" 00001
fi
exec 3>&-
wait "$host_pid"
host_pid=
exec 4<&-
echo "Isolation OK: control and embedded host after SIGKILL, restart, file limit ($status) and failed Cargo build."
