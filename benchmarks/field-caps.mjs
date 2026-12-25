// Compare field capabilities on disposable indexes of loopback servers.
// Every expectation is fixed here, so the same run must pass on RustSearch
// and on the OpenSearch 3.9.0 reference. Metadata fields such as _id are
// left out, because RustSearch does not report them.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/field-caps.mjs PORT [SECOND_PORT]');
const cap = (type, searchable, aggregatable) => ({[type]: {type, searchable, aggregatable}});
const mapping = {properties: {
  k: {type: 'keyword'}, n: {type: 'long'}, d: {type: 'double'}, b: {type: 'boolean'}, w: {type: 'date'},
  t: {type: 'text', fields: {keyword: {type: 'keyword'}}}, a: {properties: {b: {properties: {c: {type: 'long'}}}}},
  v: {type: 'nested', properties: {c: {type: 'keyword'}}}
}};
const everything = {
  k: cap('keyword', true, true), n: cap('long', true, true), d: cap('double', true, true), b: cap('boolean', true, true),
  w: cap('date', true, true), t: cap('text', true, false), 't.keyword': cap('keyword', true, true),
  a: cap('object', false, false), 'a.b': cap('object', false, false), 'a.b.c': cap('long', true, true),
  v: cap('nested', false, false), 'v.c': cap('keyword', true, true)
};
const pick = (...names) => Object.fromEntries(names.map(name => [name, everything[name]]));
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port) <= 65535);
  const root = 'http://127.0.0.1:' + port;
  const name = 'caps-' + randomUUID();
  async function send(method, path, body) {
    const response = await fetch(root + path, {
      method, redirect: 'error', signal: AbortSignal.timeout(15000),
      headers: {'Content-Type': 'application/json'},
      body: body === undefined ? undefined : JSON.stringify(body)
    });
    return {status: response.status, data: await response.json()};
  }
  const created = await send('PUT', '/' + name, {settings: {number_of_shards: 1, number_of_replicas: 0}, mappings: mapping});
  assert.equal(created.status, 200, JSON.stringify(created));
  try {
    const caps = async (fields, method = 'GET') => {
      const reply = await send(method, `/${name}/_field_caps?fields=${fields}`);
      assert.equal(reply.status, 200, JSON.stringify(reply));
      assert.deepEqual(reply.data.indices, [name]);
      return Object.fromEntries(Object.entries(reply.data.fields).filter(([field]) => !field.startsWith('_')));
    };
    assert.deepEqual(await caps('*'), everything);
    assert.deepEqual(await caps('k,n'), pick('k', 'n'));
    assert.deepEqual(await caps('k,n', 'POST'), pick('k', 'n'));
    assert.deepEqual(await caps('*c'), pick('a', 'a.b', 'a.b.c', 'v', 'v.c'));
    assert.deepEqual(await caps('a.*'), pick('a', 'a.b', 'a.b.c'));
    assert.deepEqual(await caps('t*'), pick('t', 't.keyword'));
    assert.deepEqual(await caps('t.keyword'), pick('t.keyword'));
    assert.deepEqual(await caps('v.c'), pick('v', 'v.c'));
    assert.deepEqual(await caps('a.b'), {});
    assert.deepEqual(await caps('t,t'), pick('t'));
    assert.deepEqual(await caps('nope'), {});
    const empty = await send('GET', `/${name}/_field_caps`);
    assert.equal(empty.status, 400, JSON.stringify(empty));
    const missing = await send('GET', `/missing-${randomUUID()}/_field_caps?fields=k`);
    assert.deepEqual([missing.status, missing.data.error.type], [404, 'index_not_found_exception']);
    // _mappings adds fields like _mapping.
    const added = await send('PUT', `/${name}/_mappings`, {properties: {z: {type: 'long'}}});
    assert.deepEqual([added.status, added.data], [200, {acknowledged: true}]);
    assert.deepEqual(await caps('z'), {z: cap('long', true, true)});
    // Over several indexes only a field with different types names them.
    const other = 'caps-' + randomUUID();
    assert.equal((await send('PUT', '/' + other, {settings: {number_of_shards: 1, number_of_replicas: 0},
      mappings: {properties: {k: {type: 'keyword'}, n: {type: 'double'}}}})).status, 200);
    try {
      const both = {k: cap('keyword', true, true), z: cap('long', true, true), n: {
        long: {type: 'long', searchable: true, aggregatable: true, indices: [name]},
        double: {type: 'double', searchable: true, aggregatable: true, indices: [other]}
      }};
      for (const method of ['GET', 'POST']) {
        const reply = await send(method, `/${other},${name}/_field_caps?fields=k,n,z`);
        assert.deepEqual([reply.status, reply.data], [200, {indices: [name, other].sort(), fields: both}]);
        const all = await send(method, '/_field_caps?fields=k,n,z');
        assert.equal(all.status, 200);
        assert.ok([name, other].every(index => all.data.indices.includes(index)));
        assert.ok(all.data.fields.n.long.indices.includes(name) && all.data.fields.n.double.indices.includes(other));
      }
      const absent = await send('GET', `/${name},missing-${randomUUID()}/_field_caps?fields=k`);
      assert.deepEqual([absent.status, absent.data.error.type], [404, 'index_not_found_exception']);
    } finally {
      assert.equal((await send('DELETE', '/' + other)).status, 200);
    }
    console.log(port, 'field capabilities of 12 fields, 11 selections, 2 refusals, _mappings and two indexes together passed');
  } finally {
    assert.equal((await send('DELETE', '/' + name)).status, 200);
  }
}
