#!/usr/bin/env bash
# Independent checks. No external service or existing catalog required.
set -euo pipefail
cd "$(dirname "$0")"
node benchmarks/documentation.mjs
ruby benchmarks/routes.rb
bash benchmarks/installer.sh
bash benchmarks/release-staging.sh
python3 -B benchmarks/check_notices.py
node benchmarks/assess.mjs
node benchmarks/assess-https.mjs
node --check benchmarks/export-security.mjs
node --check benchmarks/million.mjs
node benchmarks/million.mjs --fifty-million --check
node benchmarks/isolated-check.mjs
node --check benchmarks/mixed.mjs
node --check benchmarks/downgrade.mjs
node --check benchmarks/publisher-loss.mjs
node benchmarks/export-https.mjs
node benchmarks/compare-exports.mjs
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo audit --quiet
cargo build --locked -p rustsearch-server
bash benchmarks/isolation.sh
node benchmarks/rotation.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/transfer-rs2.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/admission.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/access-audit.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/reader-isolation.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/source-grant.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/filtered-search.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/audit-trail.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/replication-monitor.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/backup-rs2.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/restore-drill.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/advance-rs2.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/commit-crash.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/commit-crash.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch" --rebuild
node benchmarks/translog-crash.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/delete-by-query.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/update-by-query.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/document-forms.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/tls.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/reload.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/identity.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/provider-keys.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/bulk-update.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/nested-bool.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/search-forms.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/cluster-partition.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/cluster-replace.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/cluster-tls.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/cluster-restore.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/cluster-transfer.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/cluster-block.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/cluster-witness.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/cluster-snapshots.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/shards.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/reshard.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/remote-search.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
if [[ "${RUSTSEARCH_TEST_COMMIT_CRASH:-0}" == 1 ]]; then
  node benchmarks/publisher-loss.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
  cargo test --locked -p rustsearch-core --test merge_crash -- --ignored --exact recover_interrupted_merge
  node benchmarks/commit-crash.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch" --kill
  node benchmarks/commit-crash.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch" --rebuild --kill
fi
node benchmarks/passages.mjs
node benchmarks/mcp.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
scratch=$(mktemp -d)
pid=
cleanup() {
  if [[ -n $pid ]]; then
    kill -INT "$pid" 2>/dev/null || true
    wait "$pid" || true
  fi
  rm -rf "$scratch"
}
trap cleanup EXIT
mkdir "$scratch/backups"
"${CARGO_TARGET_DIR:-target}/debug/rustsearch" --data "$scratch/data" --backup-root "$scratch/backups" --bind 127.0.0.1:0 >"$scratch/listen" &
pid=$!
for _ in {1..100}; do
  if [[ -s $scratch/listen ]]; then break; fi
  kill -0 "$pid"
  sleep 0.1
done
read -r line <"$scratch/listen"
port=${line##*:}
bash server/demo.sh "$port"
node benchmarks/catalog.mjs "$port"
node benchmarks/nested.mjs --require-nested "$port"
node benchmarks/parity.mjs "$port"
node benchmarks/score-forms.mjs "$port"
node benchmarks/bucket-metrics.mjs "$port"
node benchmarks/stemming.mjs "$port"
node benchmarks/fold.mjs "$port"
node benchmarks/decompound.mjs "$port"
node benchmarks/synonym.mjs "$port"
node benchmarks/synonym-search.mjs "$port"
node benchmarks/analyze.mjs "$port"
node benchmarks/aliases.mjs "$port"
node benchmarks/rollover.mjs "$port"
node benchmarks/write-alias.mjs "$port"
node benchmarks/templates.mjs "$port"
node benchmarks/cat-aliases.mjs "$port"
node benchmarks/refresh.mjs "$port"
node benchmarks/cat-indices.mjs "$port"
node benchmarks/multi-alias.mjs "$port"
node benchmarks/global-count.mjs "$port"
node benchmarks/field-mapping.mjs "$port"
node benchmarks/global-mapping.mjs "$port"
node benchmarks/segments.mjs "$port"
node benchmarks/flush.mjs "$port"
node benchmarks/cat-count.mjs "$port"
node benchmarks/cat-shards.mjs "$port"
node benchmarks/rank-eval.mjs "$port"
node benchmarks/term-vectors.mjs "$port"
node benchmarks/stats.mjs "$port"
node benchmarks/components.mjs "$port"
node benchmarks/ingest.mjs "$port"
node benchmarks/search-pipeline.mjs "$port"
node benchmarks/search-template.mjs "$port"
node benchmarks/explain.mjs "$port"
node benchmarks/reindex.mjs "$port"
node benchmarks/block.mjs "$port"
node benchmarks/closed.mjs "$port"
node benchmarks/server-tables.mjs "$port"
node benchmarks/inventory.mjs "$port"
node benchmarks/older-templates.mjs "$port"
node benchmarks/snapshots.mjs "$port"
node benchmarks/tasks.mjs "$port"
node benchmarks/revisions.mjs "$port"
node benchmarks/increment.mjs "$port"
node benchmarks/document-reference.mjs "$port"
node benchmarks/field-caps.mjs "$port"
node benchmarks/validate-query.mjs "$port"
node benchmarks/resolve-index.mjs "$port"
node benchmarks/forcemerge.mjs "$port"
node benchmarks/versions.mjs --full "$port"
node benchmarks/compare.mjs --self-test
node benchmarks/import.mjs
node benchmarks/convert-export.mjs
node benchmarks/verify-export.mjs
node benchmarks/compare-access.mjs
node benchmarks/compare-reads.mjs
node --check benchmarks/cutover.mjs
node benchmarks/csv.mjs
if [[ ${RUSTSEARCH_TEST_POSTGRESQL:-0} == 1 ]]; then
  bash benchmarks/postgresql.sh
  node benchmarks/postgres-outbox.mjs
  node benchmarks/postgres-outbox.mjs --snapshot
fi
node benchmarks/metrics.mjs "$port"
node benchmarks/collapse.mjs "$port"
node benchmarks/composite.mjs "$port"
node benchmarks/nested-aggregation.mjs "$port"
node benchmarks/filter-aggregation.mjs "$port"
node benchmarks/bucket-pipeline.mjs "$port"
node benchmarks/histogram.mjs "$port"
node benchmarks/date-histogram.mjs "$port"
node benchmarks/search-after.mjs "$port"
node benchmarks/scroll.mjs "$port"
node benchmarks/pit.mjs "$port"
node benchmarks/multi-search.mjs "$port"
node benchmarks/multi-count.mjs --private "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/msearch.mjs "$port"
node benchmarks/patterns.mjs "$port"
node benchmarks/regexp.mjs "$port"
node benchmarks/field-boost.mjs "$port"
node benchmarks/bm25.mjs "$port"
node benchmarks/suggest.mjs "$port"
node benchmarks/fuzzy.mjs "$port"
node benchmarks/autocomplete.mjs "$port"
node benchmarks/phrase.mjs "$port"
node benchmarks/source-filter.mjs "$port"
node benchmarks/highlight.mjs "$port"
node benchmarks/vectors.mjs --require-knn "$port"
node benchmarks/vector-profile.mjs "$port"
node benchmarks/vector-recall.mjs "$port"
node benchmarks/vector-references.mjs "$port"
node benchmarks/saved-search.mjs "$port"
node benchmarks/saved-search.mjs --private "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/sql-count.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/count-alert.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/shard-plan.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/count-report.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/count-deviation.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/trace-events.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/search-template.mjs "$port"
node benchmarks/percolate.mjs "$port"
node benchmarks/geo-distance.mjs "$port"
node benchmarks/relations.mjs "$port"
node benchmarks/minimum.mjs "$port"
node benchmarks/match-operator.mjs "$port"
node benchmarks/response-gzip.mjs "$port"
node benchmarks/global-msearch.mjs --private "${CARGO_TARGET_DIR:-target}/debug/rustsearch" "$port"
node benchmarks/global-mget.mjs "$port"
node benchmarks/global-bulk.mjs "$port"
node benchmarks/write.mjs "$port"
node benchmarks/dynamic.mjs "$port"
node benchmarks/stream-templates.mjs "$port"
node benchmarks/streams.mjs "$port"
bash benchmarks/agent.sh "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
bash benchmarks/failover.sh "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
bash benchmarks/replication.sh "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
bash benchmarks/follower-role.sh "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/identified-feed.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/identified-restore.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
node benchmarks/interrupt.mjs "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
bash benchmarks/feed-interruption.sh "${CARGO_TARGET_DIR:-target}/debug/rustsearch"
if grep -n "$(printf '\342\200\224')" ./*.md docs/*.md docs/*.json; then
  echo 'Use ASCII hyphens in documentation.' >&2
  exit 1
fi
