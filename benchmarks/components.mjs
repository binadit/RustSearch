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
  const simulate = '/_index_template/_simulate_index/', draft = '/_index_template/_simulate';
  const owned = new Set();
  async function send(method, path, body, expected = 200) {
    const bulk = typeof body === 'string';
    const response = await fetch('http://127.0.0.1:' + port + path, {
      method, redirect: 'error', signal: AbortSignal.timeout(15000),
      headers: {'content-type': bulk ? 'application/x-ndjson' : 'application/json'},
      body: bulk ? body : JSON.stringify(body)
    });
    const text = await response.text();
    if (response.ok && !path.startsWith(draft) && ['PUT', 'POST'].includes(method)) owned.add(path.split('/_bulk')[0].split('/_doc/')[0]);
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
  async function preview(index, properties, overlaps = []) {
    const result = await send('POST', simulate + index);
    assert.deepEqual(result.template, {settings:{}, aliases:{}, mappings:{properties}});
    const own = result.overlapping.filter(t => t.name.startsWith(prefix));
    assert.deepEqual(own.sort((a,b) => a.name.localeCompare(b.name)), overlaps);
    await send('HEAD', '/' + index, undefined, 404);
  }
  try {
    assert.equal(Object.keys(await send('POST', simulate + previous)).length, 0);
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
    const original = {sku: {type: 'keyword'}, state: {type: 'boolean'}};
    await preview(previous, original);
    const overlaps = [
      {name:prefix + '-low', index_patterns:[prefix + '-*']},
      {name:prefix + '-special', index_patterns:[prefix + '-day-special']}
    ];
    // Both overlap the winning pattern. Only the first matches the actual name.
    for (const [i, other] of overlaps.entries()) {
      const path = '/_index_template/' + other.name;
      await send('HEAD', path, undefined, 404);
      await send('PUT', path, {index_patterns:other.index_patterns, priority:412 + i*2, ...initial});
    }
    await preview(previous, original, overlaps);
    // A definition is previewed by itself, under a new name and as the
    // replacement of a stored one. None of these stores anything.
    const own = reply => {
      assert.deepEqual([reply.template.settings, reply.template.aliases], [{}, {}]);
      return [reply.template.mappings.properties, reply.overlapping.filter(t => t.name.startsWith(prefix)).sort((a, b) => a.name.localeCompare(b.name))];
    };
    const change = {...body, priority: 499, ...component({state: {type: 'keyword'}})};
    const merged = {sku: {type: 'keyword'}, state: {type: 'keyword'}};
    const everything = [{name: prefix, index_patterns: body.index_patterns}, ...overlaps].sort((a, b) => a.name.localeCompare(b.name));
    assert.deepEqual(own(await send('POST', draft + '/' + prefix)), [original, overlaps]);
    assert.deepEqual(own(await send('POST', draft + '/' + prefix, change)), [merged, overlaps]);
    assert.deepEqual(own(await send('POST', draft + '/' + prefix + '-new', change)), [merged, everything]);
    assert.deepEqual(own(await send('POST', draft, change)), [merged, everything]);
    await send('POST', draft, body, 400);
    await send('POST', draft, {...change, composed_of: [prefix + '-absent']}, 400);
    await send('POST', draft + '/' + prefix + '-new', undefined, 400);
    await send('HEAD', '/_index_template/' + prefix + '-new', undefined, 404);
    await preview(previous, original, overlaps);
    await send('PUT', '/' + previous + '/_doc/1', {sku: '0042'}, 201);
    await verify(previous, original);
    await send('POST', comp + stock, component({state: {type: 'text'}}));
    await preview(current, {sku:{type:'keyword'}, state:{type:'text'}}, overlaps);
    const bulk = await send('POST', '/' + current + '/_bulk', '{"index":{"_id":"1"}}\n{"sku":"0043"}\n');
    assert.equal(bulk.errors, false);
    await verify(current, {sku: {type: 'keyword'}, state: {type: 'text'}});
    await send('POST', parent, {...body, ...component({state: {type: 'keyword'}})});
    await preview(next, {sku:{type:'keyword'}, state:{type:'keyword'}}, overlaps);
    await send('PUT', '/' + next, {});
    await verify(next, {sku: {type: 'keyword'}, state: {type: 'keyword'}});
    await send('DELETE', parent);
    for (const id of [base, stock]) await send('DELETE', comp + id);
    await send('GET', comp + base, undefined, 404);
    await verify(previous, original);
    console.log(port, 'Component CRUD, simulation, overlaps, missing and in-use errors, ordered overrides, first writes and old mappings passed');
  } finally {
    if (owned.has(parent)) await send('DELETE', parent);
    // Template mutations and index creation share a non-blocking lock.
    const failures = [];
    for (const path of owned) {
      try { await send('DELETE', path); }
      catch (error) { failures.push(error); }
    }
    if (failures.length) throw new AggregateError(failures, 'Test cleanup failed');
  }
}
for (const port of ports) await probe(port);
