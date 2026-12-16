#!/usr/bin/env bash
# Stage a Linux image offline from a populated Cargo cache, or smoke test it
# with a local Linux container engine. Neither command pulls a base image.
set -euo pipefail

prepare() {
  cd "$(dirname "$0")/.."
  local arch target staging
  case "$1" in
    x86_64|amd64) arch=amd64; target=x86_64-unknown-linux-musl ;;
    aarch64|arm64) arch=arm64; target=aarch64-unknown-linux-musl ;;
    *) echo "Use amd64 or arm64" >&2; exit 2 ;;
  esac
  cargo zigbuild --locked --release -p rustsearch-server --target "$target"
  local binary="${CARGO_TARGET_DIR:-target}/$target/release/rustsearch"
  file "$binary" | grep -Eq 'ELF .* (statically linked|static-pie linked)' || {
    echo 'Expected a static Linux executable' >&2
    exit 1
  }
  mkdir -p target/container
  staging=$(mktemp -d "target/container/$arch.XXXXXXXX")
  mkdir -p "$staging/state/data"
  : >"$staging/state/data/.keep"
  install -m 755 "$binary" "$staging/rustsearch"
  cp Dockerfile .dockerignore LICENSE "$staging/"
  python3 packaging/notices.py >"$staging/THIRD-PARTY-NOTICES.txt"
  echo "$staging"
}

# Use only a local rootful Linux engine. nsenter lets curl probe container
# loopback without publishing a port or pulling a second image.
store=''
engine() {
  case "${RUSTSEARCH_CONTAINER_ENGINE:-docker}" in
    docker) docker --host unix:///var/run/docker.sock "$@" ;;
    podman)
      if [[ -n $store ]]; then
        podman --remote=false --root "$store/root" --runroot "$store/run" \
          --tmpdir "$store/tmp" --storage-driver=vfs "$@"
      else
        podman --remote=false "$@"
      fi ;;
    *) echo 'Expected docker or podman' >&2; return 2 ;;
  esac
}
cleanup() {
  if [[ -n ${container:-} ]]; then engine rm -f "$container" >/dev/null; fi
  if [[ -n ${volume:-} ]]; then engine volume rm "$volume" >/dev/null; fi
  if [[ -n ${image:-} ]]; then engine image rm "$image" >/dev/null; fi
  if [[ -n $store ]]; then rm -rf -- "${store:?}"; fi
}
probe() {
  local pid
  pid=$(engine inspect --format '{{.State.Pid}}' "$container")
  [[ $pid =~ ^[1-9][0-9]*$ ]]
  nsenter -t "$pid" -n curl -q --noproxy '*' -fsS --max-time 5 \
    -H 'Content-Type: application/json' "http://127.0.0.1:9200/$1" "${@:2}"
}
check() {
  [[ $(uname -s) == Linux && $EUID == 0 ]] || {
    echo "The optional smoke test needs a local Linux host with nsenter privileges" >&2
    exit 1
  }
  container=''
  volume=''
  image=''
  trap cleanup EXIT
  local tag
  tag="rustsearch-local-test:$(cat /proc/sys/kernel/random/uuid)"
  if [[ $# == 3 ]]; then
    [[ ${RUSTSEARCH_CONTAINER_ENGINE:-docker} == podman && -f $1 ]]
    [[ $2 =~ ^localhost/rustsearch:offline-[0-9a-f]{12}$ && $3 =~ ^sha256:[0-9a-f]{64}$ ]]
    store=$(mktemp -d /var/tmp/rs-oci.XXXXXXXX)
    mkdir "$store"/{root,run,tmp}
    engine load -i "$1"
    tag=$2
    local actual
    actual=$(engine image inspect --format '{{.Digest}}' "$tag")
    echo "Loaded manifest $actual"
    [[ $actual == "$3" ]]
  elif [[ ${RUSTSEARCH_CONTAINER_ENGINE:-docker} == podman ]]; then
    tag="localhost/$tag"
    engine build --network=none --pull=never --layers=false --format=docker -t "$tag" "$1"
  else
    engine build --network=none --pull=false -t "$tag" "$1"
  fi
  image=$tag
  [[ $(engine image inspect --format '{{.Config.User}}' "$image") == 65532:65532 ]]
  volume=$(engine volume create)
  container=$(engine run --pull=never -d --network=none --read-only --cap-drop=ALL \
    --security-opt=no-new-privileges --mount "type=volume,source=$volume,target=/var/lib/rustsearch/data" "$image")
  probe healthz --retry 5 --retry-connrefused | grep -F '"ok":true'
  probe test/_doc/1 -X PUT -d '{"subject":"offline printer"}' | grep -F '"result":"created"'
  engine stop -t 10 "$container" >/dev/null
  [[ $(engine inspect --format '{{.State.ExitCode}}' "$container") == 0 ]]
  engine start "$container" >/dev/null
  probe healthz --retry 5 --retry-connrefused | grep -F '"ok":true'
  probe test/_search -d '{"query":{"match":{"subject":"printer"}}}' | grep -F '"_id":"1"'
  echo 'Container smoke test passed'
}

case "${1:-}" in
  prepare) prepare "${2:-$(uname -m)}" ;;
  check) check "${2:?Supply the prepared build directory}" ;;
  check-import) check "${2:?Archive}" "${3:?Tag}" "${4:?Manifest digest}" ;;
  *) echo 'Usage: bash benchmarks/container.sh prepare [amd64|arm64] | check DIRECTORY | check-import ARCHIVE TAG DIGEST' >&2; exit 2 ;;
esac
