#!/usr/bin/env bash
# Run against a standalone RustSearch server on a local port.
set -euo pipefail
port=${1:-9200}
[[ $port =~ ^[0-9]{1,5}$ ]] || exit 2
base="http://127.0.0.1:$port/shoes-$$-$RANDOM"
curl -fsS -X PUT "$base" -H 'Content-Type: application/json' --data-binary @- <<'JSON' | jq -e '.acknowledged'
{"mappings":{"properties":{"name":{"type":"text"},"ean":{"type":"keyword"},"color":{"type":"keyword"},"size":{"type":"long"},"price":{"type":"long"}}}}
JSON
trap 'curl -fsS -X DELETE "$base" >/dev/null' EXIT
curl -fsS "$base/_bulk" -H 'Content-Type: application/x-ndjson' --data-binary @- <<'JSON' | jq -e '.errors == false'
{"index":{"_id":"black-42"}}
{"name":"Atlas werkschoen","ean":"0000000001007","color":"black","size":42,"price":7800}
{"index":{"_id":"white-43"}}
{"name":"Atlas werkschoen","ean":"0000000001014","color":"white","size":43,"price":8500}
JSON
search() {
    curl -fsS "$base/_search" -H 'Content-Type: application/json' --data-binary "$1"
}
search '{"query":{"term":{"ean":"0000000001007"}}}' | jq -e '.hits.hits[0]._id=="black-42"'
search '{"query":{"bool":{"filter":[{"term":{"size":43}},{"term":{"color":"black"}}]}}}' | jq -e '.hits.total.value==0'
search '{"query":{"bool":{"must":{"match":{"name":"werkschoen"}},"filter":{"range":{"price":{"lt":9000}}}}},"sort":[{"price":"asc"}],"aggs":{"colors":{"terms":{"field":"color"}}}}' |
    jq -e 'select(.hits.total.value==2 and .hits.hits[0]._id=="black-42" and (.aggregations.colors.buckets | length)==2)'
