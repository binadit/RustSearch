// Only use disposable loopback servers. Never log the global template inventory.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

async function run(port) {
  const base = 'http://127.0.0.1:' + port;
  const prefix = 'tpl-' + randomUUID() + '-';
  const low = prefix + 'default';
  const high = prefix + 'preferred';
  const tie = prefix + 'tie';
  const exact = prefix + 'items-special';
  const fallback = prefix + 'fallback';
  const owned = new Set();

  async function call(method, path, body, status = 200) {
    const ndjson = typeof body === 'string';
    const response = await fetch(base + path, {
      method, redirect: 'error', signal: AbortSignal.timeout(30000),
      headers: {'Content-Type': ndjson ? 'application/x-ndjson' : 'application/json'},
      body: ndjson ? body : JSON.stringify(body)
    });
    const text = await response.text();
    if (response.ok && path.startsWith('/_index_template/' + prefix)
        && (method === 'PUT' || method === 'POST')) owned.add(path);
    assert.equal(response.status, status, method + ' ' + path + ' returned ' + response.status);
    return text && status < 300 ? JSON.parse(text) : null;
  }

  function spec(priority, patterns, marker) {
    return {priority, index_patterns: patterns,
      template: {mappings: {properties: {sku: {type: 'keyword'}, [marker]: {type: 'long'}}}}};
  }
  async function putTemplate(method, name, body) {
    const path = '/_index_template/' + name;
    if (!owned.has(path)) await call('HEAD', path, undefined, 404);
    const result = await call(method, path, body);
    assert.equal(result.acknowledged, true);
    await call('HEAD', path);
    const data = await call('GET', path);
    const matches = data.index_templates.filter(row => row.name === name);
    assert.equal(matches.length, 1);
    const actual = matches[0].index_template;
    assert.equal(actual.priority, body.priority);
    assert.deepEqual(actual.index_patterns, body.index_patterns);
    assert.deepEqual(actual.template.mappings.properties, body.template.mappings.properties);
  }
  async function inventory(names) {
    const rows = (await call('GET', '/_index_template')).index_templates;
    const visible = rows.filter(row => row.name.startsWith(prefix)).map(row => row.name);
    assert.deepEqual(visible.sort(), [...names].sort());
  }
  async function remove(path) {
    assert.ok(owned.has(path));
    const result = await call('DELETE', path);
    owned.delete(path);
    assert.equal(result.acknowledged, true);
    await call('HEAD', path, undefined, 404);
  }
  async function verifyMapping(index, properties) {
    const data = await call('GET', '/' + index + '/_mapping');
    assert.deepEqual(data[index].mappings.properties, properties);
  }
  async function create(index, properties, mode) {
    const path = '/' + index;
    await call('HEAD', path, undefined, 404);
    const doc = {sku: '0042'};
    if (mode === 'first') {
      await call('PUT', path + '/_doc/a?refresh=true', doc, 201);
      owned.add(path);
    } else if (mode === 'bulk') {
      const lines = [JSON.stringify({index: {_id: 'a'}}), JSON.stringify(doc)];
      const result = await call('POST', path + '/_bulk?refresh=true', lines.join('\n') + '\n');
      owned.add(path);
      assert.equal(result.errors, false);
      assert.equal(result.items[0].index.status, 201);
    } else {
      const result = await call('PUT', path, mode);
      owned.add(path);
      assert.equal(result.acknowledged, true);
    }
    await verifyMapping(index, properties);
    if (mode === 'first' || mode === 'bulk') {
      const query = {term: {sku: '0042'}};
      const found = await call('POST', path + '/_search', {query});
      assert.equal(found.hits.total.value, 1);
      assert.deepEqual(found.hits.hits[0]._source, doc);
    }
  }

  try {
    const patterns = [prefix + 'items-*', fallback];
    const broad = spec(170, patterns, 'normal');
    const preferred = spec(171, [exact], 'special');
    await putTemplate('PUT', low, broad);
    await putTemplate('POST', high, preferred);
    await inventory([low, high]);
    const listed = await (await fetch(`http://127.0.0.1:${port}/_cat/templates/${low}?format=json&h=name,index_patterns,order,version,composed_of`, {signal: AbortSignal.timeout(15000)})).json();
    assert.deepEqual(listed, [{name: low, index_patterns: `[${broad.index_patterns.join(', ')}]`, order: String(broad.priority), version: null, composed_of: '[]'}]);
    const conflict = '/_index_template/' + tie;
    await call('HEAD', conflict, undefined, 404);
    await call('PUT', conflict, spec(170, [exact], 'other'), 400);
    await call('HEAD', conflict, undefined, 404);

    const normal = broad.template.mappings.properties;
    const special = preferred.template.mappings.properties;
    await create(exact, special, 'first');
    await create(exact + '-batch', normal, 'bulk');
    await create(fallback, normal, {});
    await create(prefix + 'items-empty', normal, undefined);
    const extra = {listed: {type: 'boolean'}};
    await create(prefix + 'items-merged', {...normal, ...extra}, {mappings: {properties: extra}});

    const revised = spec(170, patterns, 'revised');
    await putTemplate('POST', low, revised);
    await verifyMapping(fallback, normal);
    await create(prefix + 'items-next', revised.template.mappings.properties, {});
    await remove('/_index_template/' + high);
    await remove('/_index_template/' + low);
    await inventory([]);
    await verifyMapping(exact, special);
    await verifyMapping(fallback, normal);
    console.log(port, 'Template CRUD, conflict, priority, first writes, empty creation, merge and isolation passed');
  } finally {
    const cleanup = await Promise.allSettled([...owned].map(remove));
    const errors = cleanup.filter(item => item.status === 'rejected');
    if (errors.length) throw new AggregateError(errors.map(item => item.reason), 'Local test cleanup failed');
  }
}

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/templates.mjs PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(+port <= 65535);
  await run(port);
}
