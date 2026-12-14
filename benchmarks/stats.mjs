// Use disposable loopback servers. Delete only the newly created fixture.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/stats.mjs PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(+port <= 65535);
  const name = 'stats-' + randomUUID();
  const base = '/' + name;
  async function call(path, method = 'GET', body, status = 200) {
    const response = await fetch('http://127.0.0.1:' + port + path, {
      method, redirect:'error', signal:AbortSignal.timeout(15000),
      headers:{'content-type':path.includes('_bulk') ? 'application/x-ndjson' : 'application/json'},
      body
    });
    assert.equal(response.status, status);
    return response.json();
  }
  const route = base + '/_stats/docs';
  assert.equal((await call(route, 'GET', undefined, 404)).error.type, 'index_not_found_exception');
  const mapping = {mappings:{properties:{n:{type:'long'}}}};
  await call(base, 'PUT', JSON.stringify(mapping));
  try {
    async function check(count) {
      const scoped = await call(route);
      assert.deepEqual(Object.keys(scoped.indices), [name]);
      assert.equal(scoped._shards.failed, 0);
      assert.ok(scoped._shards.successful > 0);
      const local = scoped.indices[name];
      const global = (await call('/_stats/docs')).indices[name];
      for (const kind of ['primaries','total']) {
        assert.deepEqual(local[kind].docs, scoped._all[kind].docs);
        assert.equal(global[kind].docs.count, local[kind].docs.count);
        assert.ok(Number.isSafeInteger(local[kind].docs.deleted) && local[kind].docs.deleted >= 0);
      }
      assert.equal(local.primaries.docs.count, count);
      return local.primaries.docs.deleted;
    }
    assert.equal(await check(0), 0);
    const data = [1,2].flatMap(n => [JSON.stringify({index:{_id:String(n)}}), JSON.stringify({n})]).join('\n') + '\n';
    assert.equal((await call(base + '/_bulk?refresh=true', 'POST', data)).errors, false);
    assert.equal(await check(2), 0);
    await call(base + '/_doc/1?refresh=true', 'DELETE');
    // Lucene and Tantivy retain different physical records until merges.
    const deleted = await check(1);
    console.log(port, 'scoped and global stats passed, observed deleted:', deleted);
  } finally {
    await call(base, 'DELETE');
  }
}
