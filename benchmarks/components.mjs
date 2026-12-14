// Only write randomly named resources. Index templates are removed before their dependencies.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/components.mjs PORT [PORT ...]');
for (const port of ports) assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);

async function probe(port) {
  const prefix = 'components-' + randomUUID();
  const base = prefix + '-base';
  const stock = prefix + '-stock';
  const comp = '/_component_template/';
  const parent = '/_index_template/' + prefix;
  const owned = new Set();
  async function send(method, path, body, expected = 200) {
    const bulk = typeof body === 'string';
    const response = await fetch('http://127.0.0.1:' + port + path, {
      method, redirect: 'error', signal: AbortSignal.timeout(15000),
      headers: {'content-type': bulk ? 'application/x-ndjson' : 'application/json'},
      body: bulk ? body : JSON.stringify(body)
    });
    const text = await response.text();
    if (response.ok && ['PUT', 'POST'].includes(method)) owned.add(path.split('/_bulk')[0].split('/_doc/')[0]);
    if (response.ok && method === 'DELETE') owned.delete(path);
    assert.equal(response.status, expected, method + ' ' + path + ' returned ' + response.status);
    return text ? JSON.parse(text) : null;
  }
  const component = properties => ({template: {mappings: {properties}}});
  const body = {index_patterns: [prefix + '-day-*'], priority: 413, composed_of: [base, stock]};
  const initial = component({sku: {type: 'keyword'}, state: {type: 'long'}});
  const added = component({state: {type: 'boolean'}});
  const previous = prefix + '-day-old';
  const current = prefix + '-day-new';
  const next = prefix + '-day-next';
  async function verify(index, expected) {
    const data = await send('GET', '/' + index + '/_mapping');
    assert.deepEqual(data[index].mappings.properties, expected);
  }
  try {
    await send('HEAD', comp + base, undefined, 404);
    await send('PUT', comp + base, initial);
    await send('HEAD', comp + base);
    const named = await send('GET', comp + base);
    assert.deepEqual(named.component_templates, [{name: base, component_template: initial}]);
    const listed = await send('GET', '/_component_template');
    assert.deepEqual(listed.component_templates.filter(row => row.name === base), named.component_templates);
    await send('PUT', parent, body, 400);
    await send('POST', comp + stock, added);
    await send('PUT', parent, body);
    assert.deepEqual((await send('GET', parent)).index_templates[0].index_template.composed_of, [base, stock]);
    await send('DELETE', comp + base, undefined, 400);
    await send('PUT', '/' + previous + '/_doc/1', {sku: '0042'}, 201);
    const original = {sku: {type: 'keyword'}, state: {type: 'boolean'}};
    await verify(previous, original);
    await send('POST', comp + stock, component({state: {type: 'text'}}));
    const bulk = await send('POST', '/' + current + '/_bulk', '{"index":{"_id":"1"}}\n{"sku":"0043"}\n');
    assert.equal(bulk.errors, false);
    await verify(current, {sku: {type: 'keyword'}, state: {type: 'text'}});
    await send('POST', parent, {...body, ...component({state: {type: 'keyword'}})});
    await send('PUT', '/' + next, {});
    await verify(next, {sku: {type: 'keyword'}, state: {type: 'keyword'}});
    await send('DELETE', parent);
    for (const id of [base, stock]) await send('DELETE', comp + id);
    await send('GET', comp + base, undefined, 404);
    await verify(previous, original);
    console.log(port, 'Component CRUD, missing and in-use errors, ordered overrides, first writes and old mappings passed');
  } finally {
    if (owned.has(parent)) await send('DELETE', parent);
    const cleanup = await Promise.allSettled([...owned].map(path => send('DELETE', path)));
    assert.ok(cleanup.every(row => row.status === 'fulfilled'), 'Test cleanup failed');
  }
}
for (const port of ports) await probe(port);
