#!/usr/bin/env bash
# Run every two-port probe of check.sh against a fresh RustSearch server and a
# disposable OpenSearch reference on loopback. Each probe creates and removes
# its own uniquely named indexes. Never point this at a server with data.
# Usage: bash benchmarks/reference.sh BINARY REFERENCE_PORT [LOG_DIRECTORY]
set -uo pipefail
cd "$(dirname "$0")/.."
[[ $# == 2 || $# == 3 ]] || { echo 'Usage: benchmarks/reference.sh BINARY REFERENCE_PORT [LOG_DIRECTORY]' >&2; exit 2; }
binary=$1 reference=$2
[[ $reference =~ ^[1-9][0-9]{0,4}$ ]] || { echo 'Invalid reference port' >&2; exit 2; }
identity=$(curl -fsS --max-time 10 "http://127.0.0.1:$reference/") || { echo 'Reference not reachable' >&2; exit 1; }
jq -e '.version.distribution == "opensearch"' >/dev/null <<<"$identity" || { echo 'Reference is not OpenSearch' >&2; exit 1; }
echo "Reference OpenSearch $(jq -r .version.number <<<"$identity")"
logs=${3:-$(mktemp -d)}
mkdir -p "$logs"
scratch=$(mktemp -d)
mkdir "$scratch/backups"
"$binary" --data "$scratch/data" --backup-root "$scratch/backups" --bind 127.0.0.1:0 >"$scratch/listen" &
pid=$!
trap 'kill -INT $pid 2>/dev/null; wait $pid 2>/dev/null; rm -rf "$scratch"' EXIT
for _ in {1..100}; do [[ -s $scratch/listen ]] && break; sleep 0.1; done
read -r line <"$scratch/listen"
port=${line##*:}
# These probes check RustSearch extensions on one port only.
single='vector-profile.mjs|vector-recall.mjs|vector-references.mjs'
passed=0 failed=0
while read -r command; do
  name=$(awk '{print $2}' <<<"$command" | xargs basename)
  [[ $name =~ ^($single)$ ]] && continue
  run=${command//\"\$port\"/$port $reference}
  if timeout 400 bash -c "$run" >"$logs/$name.log" 2>&1 </dev/null; then
    passed=$((passed + 1))
  else
    failed=$((failed + 1))
    echo "FAIL $name (see $logs/$name.log)"
  fi
done < <(grep '"\$port"' check.sh | grep -v 'demo.sh\|--private')
echo "$passed probes passed and $failed failed against RustSearch and the reference"
[[ $failed == 0 ]]
