// Compare the shard of an ID with a running OpenSearch. Creates and removes
// its own empty indexes on one disposable loopback server and writes no
// documents. Not part of check.sh, because it needs that server.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {shardOf} from '../tools/reshard.mjs';

const [port, ...extra] = process.argv.slice(2);
assert.ok(/^[1-9]\d{0,4}$/.test(port ?? '') && extra.length === 0, 'Usage: node benchmarks/placement.mjs OPENSEARCH_PORT');
async function call(method, path, body) {
  const response = await fetch(`http://127.0.0.1:${port}${path}`, {method, redirect: 'error', signal: AbortSignal.timeout(60000),
    headers: {'content-type': 'application/json'}, body: JSON.stringify(body)});
  const reply = await response.json();
  assert.equal(response.status, 200, `${method} ${JSON.stringify(reply.error?.type)}`);
  return reply;
}
const {version} = await call('GET', '/');
assert.equal(version.distribution, 'opensearch');
const ids = [...Array.from({length: 120}, (_, n) => `item-${n}`), ...Array.from({length: 60}, () => randomUUID()),
  'a', 'A', '0', '007', 'caf\u00e9', 'cafe\u0301', '\u{1f600}', 'x'.repeat(200), 'a b', 'a/b', '\u4e2d\u6587'];
let compared = 0, defaults = 0;
for (const shards of [1, 2, 3, 5, 7, 8]) {
  // Without the setting OpenSearch leaves room for a later split and then
  // places documents in another way.
  for (const plain of [false, true]) {
    const index = `placement-${randomUUID()}`;
    await call('PUT', `/${index}`, {settings: {index: {number_of_shards: shards, number_of_replicas: 0, ...(plain ? {} : {number_of_routing_shards: shards})}}});
    try {
      for (const id of ids) {
        const {shards: [[{shard}]]} = await call('GET', `/${index}/_search_shards?routing=${encodeURIComponent(id)}`);
        if (plain) defaults += shard === shardOf(id, shards) ? 0 : 1;
        else {
          assert.equal(shard, shardOf(id, shards), `${JSON.stringify(id)} over ${shards} shards`);
          compared++;
        }
      }
    } finally {
      await call('DELETE', `/${index}`);
    }
  }
}
console.log(`${compared} placements equal to OpenSearch ${version.number} with number_of_routing_shards set, ${defaults} of as many differ without it`);
