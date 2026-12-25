// Use disposable loopback servers. Delete only the newly created fixture.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/inventory.mjs PORT [PORT ...]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(+port <= 65535);
  const name = 'inventory-' + randomUUID(), base = '/' + name;
  async function call(method, path, status = 200, body) {
    const response = await fetch('http://127.0.0.1:' + port + path, {method, redirect: 'error', signal: AbortSignal.timeout(30000),
      headers: {'content-type': path.includes('_bulk') ? 'application/x-ndjson' : 'application/json'}, body});
    assert.equal(response.status, status, `${method} ${path} returned ${response.status}`);
    return response.json();
  }
  assert.deepEqual(await call('GET', base + '/_search_shards'), {nodes: {}, indices: {}, shards: []});
  for (const [method, path] of [['GET', '/_stats'], ['POST', '/_cache/clear']]) {
    assert.equal((await call(method, base + path, 404)).error.type, 'index_not_found_exception');
  }
  await call('PUT', base, 200, JSON.stringify({settings: {number_of_shards: 1, number_of_replicas: 0}, mappings: {properties: {n: {type: 'long'}}}}));
  try {
    const rows = Array.from({length: 50}, (_, n) => `{"index":{"_id":"${n}"}}\n{"n":${n}}\n`).join('');
    assert.equal((await call('POST', base + '/_bulk?refresh=true', 200, rows)).errors, false);
    const one = await call('GET', base + '/_stats'), all = await call('GET', '/_stats');
    assert.deepEqual(Object.keys(one.indices), [name]);
    assert.equal(one._shards.failed, 0);
    for (const kind of ['primaries', 'total']) {
      const stats = one.indices[name][kind];
      assert.deepEqual(stats.docs, one._all[kind].docs);
      assert.deepEqual([stats.docs.count, stats.docs.deleted], [50, 0]);
      assert.ok(Number.isSafeInteger(stats.store.size_in_bytes) && stats.store.size_in_bytes > 0);
      assert.equal(stats.store.size_in_bytes, one._all[kind].store.size_in_bytes);
      assert.equal(all.indices[name][kind].docs.count, 50);
      assert.ok(all._all[kind].docs.count >= 50);
    }
    const {_nodes: heard, nodes: [node, ...others], stamp} = await call('GET', '/_nodes/stats')
      .then(({_nodes, nodes}) => ({_nodes, nodes: Object.values(nodes), stamp: Object.values(nodes)[0].timestamp}));
    assert.deepEqual([heard.total, heard.failed, others.length], [1, 0, 0]);
    assert.ok(Math.abs(stamp - Date.now()) < 600000 && typeof node.name === 'string' && node.roles.includes('data'));
    const {indices: held, nodes, status, timestamp} = await call('GET', '/_cluster/stats');
    assert.ok(['green', 'yellow'].includes(status) && Math.abs(timestamp - Date.now()) < 600000);
    assert.ok(held.count >= 1 && held.shards.primaries >= held.count);
    assert.deepEqual([nodes.count.total, nodes.versions.length], [1, 1]);
    for (const section of [node.indices, held]) {
      assert.ok(section.docs.count >= 50 && Number.isSafeInteger(section.docs.deleted));
      assert.ok(section.store.size_in_bytes >= one._all.total.store.size_in_bytes);
    }
    for (const method of ['GET', 'POST']) {
      const {nodes, indices, shards} = await call(method, base + '/_search_shards');
      assert.deepEqual(indices, {[name]: {}});
      assert.equal(shards.length, 1);
      const [[shard, ...copies]] = shards;
      assert.equal(copies.length, 0);
      const {state, primary, shard: number, index, relocating_node: moving} = shard;
      assert.deepEqual([state, primary, number, index, moving], ['STARTED', true, 0, name, null]);
      assert.equal(typeof nodes[shard.node].name, 'string');
      const every = await call(method, '/_search_shards');
      assert.equal(every.shards.filter(([first]) => first.index === name).length, 1);
    }
    for (const path of ['/_cache/clear', '/_cache/clear?query=true', '/_cache/clear?fielddata=true&request=true']) {
      assert.deepEqual((await call('POST', base + path))._shards, {total: 1, successful: 1, failed: 0});
    }
    const {_shards} = await call('POST', '/_cache/clear');
    assert.ok(_shards.successful >= 1 && _shards.failed === 0);
    assert.equal((await call('GET', base + '/_count')).count, 50);
    console.log(port, 'Statistics, search targets and cache clearing passed');
  } finally {
    await call('DELETE', base);
  }
}
