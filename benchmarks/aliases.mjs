// Common read-alias workflow only. RustSearch deliberately rejects alias writes.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/aliases.mjs PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(+port <= 65535);
  const base = 'http://127.0.0.1:' + port;
  const alias = 'active-' + randomUUID();
  const blue = 'blue-' + randomUUID();
  const green = 'green-' + randomUUID();
  const created = [];
  let current;
  async function call(method, path, body, expected = 200) {
    const response = await fetch(base + path, {
      method, redirect: 'error', signal: AbortSignal.timeout(30000),
      headers: {'Content-Type':'application/json'}, body: JSON.stringify(body)
    });
    const text = await response.text();
    assert.equal(response.status, expected, method + ' ' + path + ' ' + text.slice(0,200));
    return text ? JSON.parse(text) : null;
  }
  async function verify(index) {
    const path = '/' + alias;
    await call('HEAD', '/_alias/' + alias);
    assert.deepEqual(await call('GET', '/_alias/' + alias), {[index]:{aliases:{[alias]:{}}}});
    const doc = await call('GET', path + '/_doc/a');
    assert.equal(doc._index, index);
    assert.deepEqual(doc._source, {edition:index});
    assert.deepEqual(await call('GET', path + '/_source/a'), {edition:index});
    const mapping = await call('GET', path + '/_mapping');
    assert.equal(mapping[index].mappings.properties.edition.type, 'keyword');
    const query = {query:{term:{edition:index}}};
    assert.equal((await call('POST', path + '/_count', query)).count, 1);
    const hits = (await call('POST', path + '/_search', query)).hits;
    const explanation = await call('POST', path + '/_explain/a', query);
    assert.equal(explanation._index, index);
    assert.equal(explanation.matched, true);
    assert.equal(hits.total.value, 1);
    assert.equal(hits.hits[0]._index, index);
  }
  const add = index => ({add:{index,alias}});
  const remove = index => ({remove:{index,alias}});
  async function change(...actions) {
    assert.equal((await call('POST', '/_aliases', {actions})).acknowledged, true);
    current = actions.at(-1).add?.index;
  }
  try {
    for (const index of [blue,green]) {
      await call('PUT', '/' + index, {mappings:{properties:{edition:{type:'keyword'}}}});
      created.push(index);
      await call('PUT', '/' + index + '/_doc/a?refresh=true', {edition:index}, 201);
    }
    await call('HEAD', '/_alias/' + alias, undefined, 404);
    await change(add(blue));
    await verify(blue);
    await change(remove(blue), add(green));
    await verify(green);
    await change(remove(green), add(blue));
    await verify(blue);
    await change(remove(blue));
    await call('HEAD', '/_alias/' + alias, undefined, 404);
    console.log(port, 'Read alias passed: add, resolve, atomic switch, rollback, explain, remove');
  } finally {
    try {
      if (current) await change(remove(current));
    } finally {
      await Promise.all(created.map(index => call('DELETE', '/' + index)));
    }
  }
}
