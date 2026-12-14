#!/usr/bin/env bash
# Optional disposable Linux check. No remote engine, host mount or published port.
set -euo pipefail
[[ $# == 1 && $(uname -s) == Linux && $EUID == 0 && -e /sys/fs/cgroup/cgroup.controllers ]] || {
  echo "Usage on a disposable rootful Linux cgroup v2 host: bash benchmarks/tmpfs.sh STAGING" >&2
  exit 2
}
for command in podman curl nsenter file; do command -v "$command" >/dev/null; done
engine() { podman --remote=false "$@"; }
stage=$1
scratch=$(mktemp -d)
token=$(cat /proc/sys/kernel/random/uuid)
tag="localhost/rustsearch-tmpfs:$token"
image=''
control=''
trial=''
cleanup() {
  local id
  for id in "$trial" "$control"; do
    if [[ $id =~ ^[0-9a-f]{64}$ ]]; then engine rm -f "$id" >/dev/null; fi
  done
  if [[ -n $image ]]; then engine image rm "$tag" >/dev/null; fi
  rm -rf "$scratch"
}
trap cleanup EXIT
trap 'exit 1' INT TERM
install -m755 "$stage/rustsearch" "$scratch/rustsearch"
if [[ -f $stage/tmpfs-fill ]]; then
  install -m755 "$stage/tmpfs-fill" "$scratch/tmpfs-fill"
else
  cc -static -Os -Wall -Wextra -Werror "$(dirname "$0")/tmpfs-fill.c" -o "$scratch/tmpfs-fill"
fi
for exe in rustsearch tmpfs-fill; do
  file "$scratch/$exe" | grep -Eq 'ELF .* (statically linked|static-pie linked)'
done
cat >"$scratch/Dockerfile" <<'IMAGE'
FROM scratch
COPY rustsearch tmpfs-fill /
USER 65532:65532
STOPSIGNAL SIGINT
ENTRYPOINT ["/rustsearch","--data","/probe/catalog","--bind","127.0.0.1:9200"]
IMAGE
engine build --network=none --pull=never --layers=false --format=docker -t "$tag" "$scratch"
image=$tag
start() {
  engine run --detach --pull=never --network=none --read-only --cap-drop=ALL \
    --security-opt=no-new-privileges --cgroupns=private --cpus=1 --memory=512m \
    --tmpfs /probe:rw,noexec,nosuid,nodev,size=16m,mode=1777 \
    --label "probe=$token" --env "PROBE_ID=$token" --env "PROBE_ROLE=$1" \
    --env TOKIO_WORKER_THREADS=2 --env RAYON_NUM_THREADS=2 "$image"
}
identity() {
  local info pid
  [[ $1 =~ ^[0-9a-f]{64}$ ]] || return 1
  info=$(engine inspect --format '{{.Id}} {{index .Config.Labels "probe"}} {{.State.Pid}}' "$1") || return 1
  pid=${info##* }
  [[ $info == "$1 $token $pid" && $pid =~ ^[1-9][0-9]*$ ]] || return 1
  [[ ! /proc/$pid/ns/net -ef /proc/self/ns/net ]] || return 1
  echo "$pid"
}
request() {
  local pid
  pid=$(identity "$1") || return 1
  shift
  nsenter -t "$pid" -n curl -q --noproxy '*' -sS --max-time 5 \
    -H 'Content-Type: application/json' "http://127.0.0.1:9200/$1" "${@:2}"
}
helper() {
  identity "$1" >/dev/null
  engine exec "$1" /tmpfs-fill "$2" "$token"
}
seed() {
  request "$1" healthz -f --retry 4 --retry-connrefused | grep -Fq '"ok":true'
  helper "$1" check
  request "$1" shoes/_doc/1 -f -X PUT -d "{\"ean\":\"$2\"}" | grep -Fq '"result":"created"'
}
verify() {
  local reply
  request "$1" healthz -f | grep -Fq '"ok":true'
  reply=$(request "$1" shoes/_search -f -d '{"query":{"match_all":{}}}')
  [[ $reply == *'"_id":"1"'* && $reply == *"\"ean\":\"$2\""* ]]
  echo "$3: healthy, expected document found"
}
control=$(start control)
trial=$(start trial)
[[ $trial != "$control" ]]
seed "$control" 00001
seed "$trial" 00002
verify "$control" 00001 baseline
verify "$trial" 00002 baseline
helper "$trial" fill
verify "$control" 00001 full
status=$(request "$trial" fresh/_doc/1 -X PUT -d '{"ean":"00003"}' -o /dev/null -w '%{http_code}')
[[ $status == 5?? ]] || { echo "Expected storage error, got HTTP $status" >&2; exit 1; }
[[ $(request "$trial" fresh/_mapping -o /dev/null -w '%{http_code}') == 404 ]]
verify "$control" 00001 rejected-write
verify "$trial" 00002 rejected-write
helper "$trial" release
request "$trial" fresh/_doc/1 -f -X PUT -d '{"ean":"00003"}' | grep -Fq '"result":"created"'
request "$trial" fresh/_doc/1 -f | grep -Fq '"ean":"00003"'
verify "$control" 00001 recovered
verify "$trial" 00002 recovered
echo "Isolated tmpfs ENOSPC passed (HTTP $status), retry succeeded."
