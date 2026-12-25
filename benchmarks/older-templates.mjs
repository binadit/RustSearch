// Only use disposable loopback servers. Never log the template inventory.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/older-templates.mjs PORT [PORT ...]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(+port <= 65535);
  const prefix = 'older-' + randomUUID() + '-', owned = [];
  async function call(method, path, status = 200, body) {
    const response = await fetch('http://127.0.0.1:' + port + path, {method, redirect: 'error', signal: AbortSignal.timeout(30000),
      headers: {'content-type': 'application/json'}, body: body && JSON.stringify(body)});
    const text = await response.text();
    assert.equal(response.status, status, `${method} ${path} returned ${response.status}`);
    if (method === 'PUT' && response.ok && !path.includes('/_doc/')) owned.push(path);
    return text ? JSON.parse(text) : null;
  }
  const kind = type => ({type});
  const older = (order, patterns, properties, more = {}) => ({order, index_patterns: patterns.map(name => prefix + name), mappings: {properties}, ...more});
  const mapping = async name => (await call('GET', `/${prefix}${name}/_mapping`))[prefix + name].mappings.properties;
  const at = name => `/_template/${prefix}${name}`;
  try {
    await call('HEAD', at('base'), 404);
    assert.deepEqual(await call('GET', at('base'), 404), {});
    assert.equal((await call('DELETE', at('base'), 404)).error.type, 'index_template_missing_exception');
    const base = older(1, ['logs-*', 'single'], {code: kind('long'), host: kind('keyword')}, {version: 7});
    assert.equal((await call('PUT', at('base'), 200, base)).acknowledged, true);
    await call('PUT', at('a-top'), 200, older(3, ['logs-app-*'], {code: kind('keyword'), level: kind('keyword')}));
    await call('PUT', at('z-under'), 200, older(0, ['logs-*'], {level: kind('long'), any: kind('boolean')}));
    await call('HEAD', at('base'));
    const {[prefix + 'base']: stored, ...others} = await call('GET', at('base'));
    assert.deepEqual(others, {});
    assert.deepEqual([stored.order, stored.version, stored.index_patterns, stored.aliases, stored.mappings.properties],
      [1, 7, base.index_patterns, {}, base.mappings.properties]);
    const listed = Object.keys(await call('GET', '/_template')).filter(name => name.startsWith(prefix));
    assert.deepEqual(listed.sort(), ['a-top', 'base', 'z-under'].map(name => prefix + name));
    assert.deepEqual(await call('GET', `/_cat/templates/${prefix}base?format=json&h=name,index_patterns,order,version,composed_of`),
      [{name: prefix + 'base', index_patterns: `[${base.index_patterns.join(', ')}]`, order: '1', version: '7', composed_of: ''}]);

    // All matching templates stack, and the highest order wins per field.
    await call('PUT', `/${prefix}logs-app-1`);
    assert.deepEqual(await mapping('logs-app-1'), {code: kind('keyword'), host: kind('keyword'), level: kind('keyword'), any: kind('boolean')});
    await call('PUT', `/${prefix}logs-web/_doc/1`, 201, {code: 7, host: 'a'});
    owned.push(`/${prefix}logs-web`);
    assert.deepEqual(await mapping('logs-web'), {code: kind('long'), host: kind('keyword'), level: kind('long'), any: kind('boolean')});
    await call('PUT', `/${prefix}single`);
    assert.deepEqual(await mapping('single'), base.mappings.properties);

    // One index template for the name switches the older ones off.
    await call('PUT', `/_index_template/${prefix}new`, 200, {index_patterns: [prefix + 'logs-new-*'], priority: 500, template: {mappings: {properties: {only: kind('keyword')}}}});
    await call('PUT', `/${prefix}logs-new-1`);
    assert.deepEqual(await mapping('logs-new-1'), {only: kind('keyword')});

    // Replaced and removed templates leave existing indexes alone.
    await call('POST', at('base'), 200, older(1, ['logs-*'], {code: kind('double')}));
    await call('DELETE', at('a-top'));
    owned.splice(owned.indexOf(at('a-top')), 1);
    await call('HEAD', at('a-top'), 404);
    await call('PUT', `/${prefix}logs-app-2`);
    assert.deepEqual(await mapping('logs-app-2'), {code: kind('double'), level: kind('long'), any: kind('boolean')});
    assert.deepEqual((await mapping('logs-app-1')).code, kind('keyword'));
    await call('PUT', at('bad'), 400, {order: 1, index_patterns: []});
    console.log(port, 'Older templates: stacking by order, precedence of index templates, replacement and removal passed');
  } finally {
    // One change of templates at a time. Others get 429.
    const errors = [];
    for (const path of new Set(owned)) await call('DELETE', path).catch(error => errors.push(error));
    if (errors.length) throw new AggregateError(errors, 'Local test cleanup failed');
  }
}
