// Disposable local servers only. Never follow redirects or target existing data.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/global-bulk.mjs PORT [PORT ...]');
for (const port of ports) assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);

async function probe(port) {
  const east = 'bulk-east-' + randomUUID();
  const west = 'bulk-west-' + randomUUID();
  const own = [];
  async function send(method, path, body, expected = 200) {
    const bulk = typeof body === 'string';
    const response = await fetch('http://127.0.0.1:' + port + path, {
      method, redirect: 'error', signal: AbortSignal.timeout(15000),
      headers: {'content-type': bulk ? 'application/x-ndjson' : 'application/json'},
      body: bulk ? body : JSON.stringify(body)
    });
    const text = await response.text();
    assert.equal(response.status, expected, method + ' ' + path + ' returned ' + response.status);
    return JSON.parse(text);
  }

  const reference = (await send('GET', '/')).version.distribution === 'opensearch';
  async function batch(method, entries, pipeline = '') {
    const lines = [];
    for (const [action, _index, _id, doc] of entries) {
      lines.push(JSON.stringify({[action]: {_index, _id}}));
      if (doc !== null) lines.push(JSON.stringify(doc));
    }
    const result = await send(method, '/_bulk?refresh=true' + (pipeline ? '&pipeline=' + pipeline : ''), lines.join('\n') + '\n');
    assert.ok(Number.isFinite(result.took) && result.took >= 0);
    assert.equal(result.errors, entries.some(row => row[4] >= 400));
    assert.equal(result.items.length, entries.length);
    // OpenSearch 3.9.0 can swap processor errors from different indexes.
    // Require every response exactly once and keep every other position strict.
    const rejected = new Map();
    if (reference && pipeline) {
      for (const [i, entry] of entries.entries()) {
        if (entry[4] !== 400) continue;
        const row = result.items[i];
        const [item] = Object.values(row);
        const key = JSON.stringify([item._index, item._id]);
        assert.equal(rejected.has(key), false);
        rejected.set(key, i);
      }
    }
    for (const [i, [action, index, id, , status, outcome]] of entries.entries()) {
      const key = JSON.stringify([index, id]);
      let position = i;
      if (reference && pipeline && status === 400) {
        assert.ok(rejected.has(key), 'Missing processor failure for ' + key);
        position = rejected.get(key);
        rejected.delete(key);
        if (position !== i) console.log(port, 'OpenSearch processor error for', key, 'expected at', i, 'received at', position);
      }
      const row = result.items[position];
      assert.deepEqual(Object.keys(row), [action]);
      const item = row[action];
      assert.deepEqual([item._index, item._id, item.status], [index, id, status]);
      if (status >= 400) {
        assert.equal(item.error.type, outcome);
        assert.ok(item.error.reason);
        assert.equal(item.result, undefined);
      } else {
        assert.equal(item.error, undefined);
        assert.equal(item.result, outcome);
      }
    }
    assert.equal(rejected.size, 0);
  }

  async function verify(index, id, source) {
    const row = await send('GET', '/' + index + '/_doc/' + id, undefined, source ? 200 : 404);
    assert.deepEqual([row._index, row._id, row.found], [index, id, Boolean(source)]);
    assert.deepEqual(row._source, source);
  }

  try {
    for (const index of [east, west]) {
      const mappings = {properties: {units: {type: 'long'}}};
      await send('PUT', '/' + index, {mappings});
      own.push(index);
    }
    await batch('PUT', [
      ['create', east, '1', {units: 11}, 201, 'created'],
      ['index', west, '1', {units: 21}, 201, 'created'],
      ['index', east, '2', {units: 12}, 201, 'created'],
      ['create', west, '2', {units: 22}, 201, 'created']
    ]);
    await verify(east, '1', {units: 11});
    await verify(west, '1', {units: 21});
    await verify(east, '2', {units: 12});
    await verify(west, '2', {units: 22});

    await batch('POST', [
      ['create', east, '1', {units: 99}, 409, 'version_conflict_engine_exception'],
      ['index', west, '1', {units: 31}, 200, 'updated'],
      ['index', east, '2', {units: 'invalid'}, 400, 'mapper_parsing_exception'],
      ['delete', west, '2', null, 200, 'deleted'],
      ['create', east, '3', {units: 13}, 201, 'created'],
      ['index', west, '3', {units: 23}, 201, 'created']
    ]);
    await verify(east, '1', {units: 11});
    await verify(west, '1', {units: 31});
    await verify(east, '2', {units: 12});
    await verify(west, '2');
    await verify(east, '3', {units: 13});
    await verify(west, '3', {units: 23});
    const pipeline = 'convert-' + randomUUID();
    const path = '/_ingest/pipeline/' + pipeline;
    await send('PUT', path, {processors: [{convert: {field: 'units', type: 'long'}}]});
    try {
      await batch('POST', [
        ['index', west, '1', {units: 'invalid'}, 400, 'illegal_argument_exception'],
        ['create', east, '4', {units: '42'}, 201, 'created'],
        ['delete', west, '3', null, 200, 'deleted'],
        ['create', east, '5', {}, 400, 'illegal_argument_exception'],
        ['index', west, '4', {units: '0043'}, 201, 'created']
      ], pipeline);
      await batch('PUT', [
        ['index', east, '4', {units: '44'}, 200, 'updated'],
        ['index', west, '4', {units: '45'}, 200, 'updated']
      ], pipeline);
      await verify(west, '1', {units: 31});
      await verify(east, '4', {units: 44});
      await verify(west, '3');
      await verify(east, '5');
      await verify(west, '4', {units: 45});
    } finally {
      await send('DELETE', path);
    }
    console.log(port, 'Global bulk passed: 17 checked actions, 15 document checks, one pipeline across two indexes');
  } finally {
    const cleanup = await Promise.allSettled(own.map(index => send('DELETE', '/' + index)));
    assert.ok(cleanup.every(row => row.status === 'fulfilled'), 'Test index cleanup failed');
  }
}

for (const port of ports) await probe(port);
