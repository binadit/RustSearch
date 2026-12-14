#!/usr/bin/env bash
# Called only by the disposable SQL fixtures with a fresh private directory.
set -euo pipefail
umask 077
dir=${1:?expected a private fixture directory}
export RUSTSEARCH_TOKEN
RUSTSEARCH_TOKEN=$(node -p "require('node:crypto').randomBytes(32).toString('hex')")
printf '%s admin\n' "$RUSTSEARCH_TOKEN" > "$dir/auth"
printf '%s\n' '{"mappings":{"properties":{"sku":{"type":"keyword"},"label":{"type":"text"},"amount":{"type":"long"},"available":{"type":"boolean"}}}}' > "$dir/mapping.json"
"${CARGO_TARGET_DIR:-target}/debug/rustsearch" --bind 127.0.0.1:0 --data "$dir/data" --auth-file "$dir/auth" > "$dir/server.log" &
pid=$!
trap 'kill -INT "$pid" 2>/dev/null || true; wait "$pid" || true' EXIT
for _ in {1..100}; do
  if [[ -s "$dir/server.log" ]] && grep -q '^RustSearch listening on ' "$dir/server.log"; then break; fi
  sleep .1
done
port=$(sed -n 's|^RustSearch listening on http://127\.0\.0\.1:\([0-9][0-9]*\)$|\1|p' "$dir/server.log")
test -n "$port"
args=("$port" products "$dir/products.ndjson" "$dir/mapping.json" "$dir/progress.sqlite")
node tools/import.mjs "${args[@]}"
node tools/import.mjs "${args[@]}" --resume
node --input-type=module - "$port" <<'JS'
import assert from 'node:assert/strict';
for (const [sku,label,amount,available] of [
  ['000042','Café\n"\\',9007199254740993n,true],
  ['000043',null,-9223372036854775808n,false]
]) {
  const response = await fetch('http://127.0.0.1:'+process.argv[2]+'/products/_source/'+sku, {
    headers:{authorization:'Bearer '+process.env.RUSTSEARCH_TOKEN},
    signal:AbortSignal.timeout(5000), redirect:'error'
  });
  assert.equal(response.status,200);
  const source = JSON.parse(await response.text(), (key,value,context) =>
    key === 'amount' ? BigInt(context.source) : value);
  assert.deepEqual(source,{sku,label,amount,available});
}
console.log('Verified both SQL records after import and resume');
JS
