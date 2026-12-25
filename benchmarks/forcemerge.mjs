// Compare an explicit segment merge on disposable indexes of loopback
// servers. The same expectations must pass on RustSearch and on the
// OpenSearch 3.9.0 reference. Only the indexes made here are merged.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/forcemerge.mjs PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port) <= 65535);
  const name = 'merge-' + randomUUID();
  async function send(method, path, body) {
    const response = await fetch(`http://127.0.0.1:${port}${path}`, {
      method, redirect: 'error', signal: AbortSignal.timeout(30000),
      headers: body ? {'Content-Type': 'application/json'} : {}, body: body && JSON.stringify(body)
    });
    return {status: response.status, data: await response.json()};
  }
  const reference = (await send('GET', '/')).data.version.distribution === 'opensearch';
  const created = await send('PUT', '/' + name, {settings: {number_of_shards: 1, number_of_replicas: 0}, mappings: {properties: {n: {type: 'long'}}}});
  assert.equal(created.status, 200, JSON.stringify(created));
  try {
    const rows = async () => {
      const {data} = await send('GET', `/${name}/_segments`);
      return Object.values(data.indices[name].shards['0'][0].segments).filter(row => row.search).map(row => [row.num_docs, row.deleted_docs]);
    };
    for (let n = 0; n < 6; n++) assert.equal((await send('PUT', `/${name}/_doc/${n}?refresh=true`, {n})).status, 201);
    assert.equal((await send('DELETE', `/${name}/_doc/0?refresh=true`)).status, 200);
    assert.ok((await rows()).length > 1);
    const before = await send('GET', `/${name}/_doc/3`);
    const expected = {status: 200, data: {_shards: {total: 1, successful: 1, failed: 0}}};
    assert.deepEqual(await send('POST', `/${name}/_forcemerge?max_num_segments=1`), expected);
    await send('POST', `/${name}/_refresh`);
    // OpenSearch keeps recent deletions in the segment for copies that have
    // to catch up: here the removed row and the deletion itself.
    assert.deepEqual(await rows(), [[5, reference ? 2 : 0]], port);
    assert.deepEqual(await send('GET', `/${name}/_doc/3`), before);
    assert.equal((await send('GET', `/${name}/_count`)).data.count, 5);
    assert.deepEqual(await send('POST', `/${name}/_forcemerge`), expected);
    const missing = await send('POST', `/${randomUUID()}/_forcemerge`);
    assert.deepEqual([missing.status, missing.data.error.type], [404, 'index_not_found_exception']);
    const wrong = await fetch(`http://127.0.0.1:${port}/${name}/_forcemerge`, {signal: AbortSignal.timeout(30000)});
    assert.equal(wrong.status, 405);
    console.log(port, 'merged an index to one segment without changing its documents');
  } finally {
    assert.equal((await send('DELETE', '/' + name)).status, 200);
  }
}
