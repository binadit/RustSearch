// Compare which names a list of indexes, aliases and data streams stands for.
// Every expectation is fixed here, so the same run must pass on RustSearch
// and on the OpenSearch 3.9.0 reference. Only disposable names are used.
import assert from 'node:assert/strict';
import {randomBytes} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/resolve-index.mjs PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port) <= 65535);
  const p = 'rsv' + randomBytes(6).toString('hex');
  const [a, b, one, two, stream] = ['-a', '-b', '-one', '-two', '-s'].map(end => p + end);
  async function send(method, path, body) {
    const response = await fetch(`http://127.0.0.1:${port}${path}`, {
      method, redirect: 'error', signal: AbortSignal.timeout(20000),
      headers: body ? {'Content-Type': 'application/json'} : {}, body: body && JSON.stringify(body)
    });
    const text = await response.text();
    return {status: response.status, data: text ? JSON.parse(text) : null};
  }
  const ok = async (...request) => {
    const reply = await send(...request);
    assert.equal(reply.status, 200, `${port} ${request[0]} ${request[1]} ${JSON.stringify(reply.data)}`);
    return reply.data;
  };
  const made = [];
  try {
    const settings = {number_of_shards: 1, number_of_replicas: 0};
    const template = {mappings: {properties: {'@timestamp': {type: 'date'}}}};
    for (const name of [a, b]) { await ok('PUT', '/' + name, {settings, mappings: {properties: {n: {type: 'long'}}}}); made.push('/' + name); }
    await ok('POST', '/_aliases', {actions: [{add: {index: a, alias: one}}]});
    await ok('POST', '/_aliases', {actions: [{add: {indices: [a, b], alias: two, is_write_index: false}}]});
    await ok('PUT', '/_index_template/' + p, {index_patterns: [stream + '*'], data_stream: {}, template});
    made.push('/_index_template/' + p);
    await ok('PUT', '/_data_stream/' + stream);
    made.push('/_data_stream/' + stream);
    const {data_streams: [{name, backing_indices: backing, timestamp_field: field}]} = await ok('GET', '/_resolve/index/' + stream);
    assert.deepEqual([name, field, backing.length], [stream, '@timestamp', 1]);
    const ia = {name: a, aliases: [one, two], attributes: ['open']}, ib = {name: b, aliases: [two], attributes: ['open']};
    const ione = {name: one, indices: [a]}, itwo = {name: two, indices: [a, b]};
    const s = {name: stream, backing_indices: backing, timestamp_field: '@timestamp'};
    const hidden = {name: backing[0], attributes: ['hidden', 'open'], data_stream: stream};
    let checked = 0;
    for (const [list, indices, aliases, streams] of [
      [`${p}-*`, [ia, ib], [ione, itwo], [s]], [a, [ia], [], []], [`${b},${a}`, [ia, ib], [], []], [one, [], [ione], []], [two, [], [itwo], []],
      [stream, [], [], [s]], [`${p}-t*,${a}`, [ia], [itwo], []], [backing[0], [hidden], [], []], [`.ds*${p}*`, [hidden], [], []],
      [`*${p}-b`, [ib], [], []], [`${p}-none`, [], [], []], [`${p}-none*`, [], [], []], [`${a},${p}-none`, [ia], [], []], [`${a},`, [ia], [], []]
    ]) {
      const found = await ok('GET', '/_resolve/index/' + list);
      assert.deepEqual(found, {indices, aliases, data_streams: streams}, `${port} ${list}`);
      checked++;
    }
    assert.equal((await send('GET', `/_resolve/index/${a}?bogus=1`)).status, 400);
    assert.equal((await send('POST', `/_resolve/index/${a}`)).status, 405);
    console.log(port, `resolved ${checked} lists of index, alias and data stream names`);
  } finally {
    // RustSearch keeps an index as long as an alias points to it.
    for (const [alias, target] of [[one, {index: a}], [two, {indices: [a, b]}]]) {
      await send('POST', '/_aliases', {actions: [{remove: {...target, alias}}]});
    }
    for (const path of made.reverse()) {
      const found = path.startsWith('/_data') ? await send('GET', path) : null;
      const tag = found?.data?.data_streams?.[0]?.indices?.at(-1)?.index_uuid;
      const removed = await fetch(`http://127.0.0.1:${port}${path}`, {method: 'DELETE', headers: tag ? {'If-Match': JSON.stringify(tag)} : {}});
      assert.ok(removed.ok, `${port} cleanup ${path} ${await removed.text()}`);
    }
  }
}
