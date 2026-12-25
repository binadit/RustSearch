// Idle disposable loopback servers only. Only the generated index and its
// alias are created and removed.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/cat-shards.mjs PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(+port <= 65535);
  async function call(path, method = 'GET', body, status = 200) {
    const res = await fetch('http://127.0.0.1:' + port + path, {
      method, redirect: 'error', signal: AbortSignal.timeout(60000),
      headers: {'content-type': 'application/json'}, body: JSON.stringify(body)
    });
    assert.equal(res.status, status, `${method} ${path} returned ${res.status}`);
    return res.json();
  }
  const reference = (await call('/')).version.distribution === 'opensearch';
  const name = 'shards-' + randomUUID(), alias = name + '-live';
  const settings = {settings: {number_of_shards: 1, number_of_replicas: 0}, mappings: {properties: {n: {type: 'long'}}}};
  await call('/' + name, 'PUT', settings);
  try {
    await call(`/${name}/_alias/${alias}`, 'PUT');
    for (let n = 0; n < 5; n++) await call(`/${name}/_doc/${n}?refresh=true`, 'PUT', {n}, 201);
    await call(`/${name}/_doc/4?refresh=true`, 'DELETE');
    const mine = rows => rows.filter(row => row.index === name);
    const pick = (row, keys) => Object.fromEntries(keys.map(key => [key, row[key]]));

    // One started primary that holds the live documents.
    const shard = {index: name, shard: '0', prirep: 'p', state: 'STARTED', docs: '4'};
    for (const path of ['/_cat/shards?format=json', `/_cat/shards/${name}?format=json`, `/_cat/shards/${alias}?format=json`]) {
      const rows = mine(await call(path));
      assert.equal(rows.length, 1, path);
      assert.deepEqual(pick(rows[0], Object.keys(shard)), shard);
      assert.ok(rows[0].node.length > 0);
    }
    assert.deepEqual(await call(`/_cat/shards/${name}?format=json&h=i,sh,p,st,d`),
      [{i: name, sh: '0', p: 'p', st: 'STARTED', d: '4'}]);

    // Live documents add up over the searchable segments.
    for (const path of ['/_cat/segments?format=json&bytes=b', `/_cat/segments/${name}?format=json&bytes=b`, `/_cat/segments/${alias}?format=json&bytes=b`]) {
      const rows = mine(await call(path)).filter(row => row.searchable === 'true');
      assert.ok(rows.length > 0, path);
      assert.equal(new Set(rows.map(row => row.segment)).size, rows.length);
      for (const row of rows) {
        assert.deepEqual([row.shard, row.prirep], ['0', 'p']);
        for (const key of ['docs.count', 'docs.deleted', 'size']) assert.match(row[key], /^\d+$/, key);
        assert.ok(Number(row.size) > 0);
      }
      assert.equal(rows.reduce((sum, row) => sum + Number(row['docs.count']), 0), 4);
    }
    const sizes = await call(`/_cat/segments/${name}?format=json&h=seg,si,dc,dd,is`);
    for (const row of sizes) {
      assert.deepEqual(Object.keys(row).sort(), ['dc', 'dd', 'is', 'seg', 'si']);
      assert.match(row.si, /^\d+(\.[1-9])?(b|kb)$/);
    }

    // Health of one name counts its shards.
    for (const path of [`/_cluster/health/${name}`, `/_cluster/health/${alias}?wait_for_status=green&timeout=30s`]) {
      const health = await call(path);
      const expected = {status: 'green', timed_out: false, active_primary_shards: 1, active_shards: 1,
        relocating_shards: 0, initializing_shards: 0, unassigned_shards: 0, active_shards_percent_as_number: 100};
      assert.deepEqual(pick(health, Object.keys(expected)), expected, path);
    }
    const all = await call('/_cluster/health');
    assert.ok(all.active_primary_shards >= 1 && all.active_shards >= all.active_primary_shards);

    const [line, ...more] = await call('/_cat/health?format=json');
    assert.equal(more.length, 0);
    const steady = {status: all.status, 'node.total': '1', 'node.data': '1', relo: '0', init: '0'};
    assert.deepEqual(pick(line, Object.keys(steady)), steady);
    assert.ok(Math.abs(Number(line.epoch) - Date.now() / 1000) < 60 && /^\d\d:\d\d:\d\d$/.test(line.timestamp));
    assert.ok(Number(line.pri) >= 1 && Number(line.shards) >= Number(line.pri));
    assert.match(line.active_shards_percent, /^\d+\.\d%$/);
    assert.deepEqual(Object.keys((await call('/_cat/health?format=json&h=st,nt,sh,p,u'))[0]).sort(), ['nt', 'p', 'sh', 'st', 'u']);
    assert.equal((await call('/_cat/health?format=json&ts=false'))[0].epoch, undefined);

    for (const path of ['/_cat/shards/absent-' + name + '?format=json', '/_cat/segments/absent-' + name + '?format=json']) {
      await call(path, 'GET', undefined, 404);
    }
    if (!reference) await call('/_cluster/health/absent-' + name, 'GET', undefined, 404);
  } finally {
    if (!reference) await call(`/${name}/_alias/${alias}`, 'DELETE');
    await call('/' + name, 'DELETE');
  }
  console.log(port, 'shard, segment and health tables and the health of one index passed');
}
