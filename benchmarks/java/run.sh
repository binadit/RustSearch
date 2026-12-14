#!/usr/bin/env bash
# Keep the server, data and Maven cache in the ignored target directory.
set -euo pipefail
cd "$(dirname "$0")/../.."
binary=${1:?Usage: bash benchmarks/java/run.sh target/debug/rustsearch [reference-port ...]}
shift
mkdir -p target/java
scratch=$(mktemp -d "$PWD/target/java/instance.XXXXXXXX")
pid=
cleanup() {
  if [[ -n "$pid" ]]; then
    kill -INT "$pid" 2>/dev/null || true
    wait "$pid" || true
  fi
  rm -r "$scratch"
}
trap cleanup EXIT
trap 'exit 1' INT TERM
"$binary" --bind 127.0.0.1:0 --data "$scratch/data" > "$scratch/port" &
pid=$!
for _ in {1..100}; do
  [[ -s "$scratch/port" ]] && break
  kill -0 "$pid"
  sleep 0.1
done
read -r line < "$scratch/port"
[[ "$line" =~ ^RustSearch\ listening\ on\ http://127\.0\.0\.1:([0-9]+)$ ]]
ports=${BASH_REMATCH[1]}
for port in "$@"; do
  [[ "$port" =~ ^[1-9][0-9]{0,4}$ && "$port" -le 65535 ]] || exit 2
  ports="$ports $port"
done
mvn -B -q -f benchmarks/java/pom.xml -Dmaven.repo.local="$PWD/target/java/repo" \
  compile exec:java -Dexec.mainClass=Probe -Dexec.args="$ports"
