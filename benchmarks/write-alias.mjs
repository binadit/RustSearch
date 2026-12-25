// Disposable loopback targets only. Each alias and both indexes use a random prefix.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/write-alias.mjs PORT [PORT ...]');
for (const port of ports) assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);

async function probe(port) {
  const alias = 'active-' + randomUUID();
  const blue = alias + '-blue';
  const green = alias + '-green';
  const own = [];
  let target;
  async function send(method, path, body, expected = 200) {
    const bulk = typeof body === 'string';
    const response = await fetch('http://127.0.0.1:' + port + '/' + path, {
      method, redirect: 'error', signal: AbortSignal.timeout(15000),
      headers: {'content-type': bulk ? 'application/x-ndjson' : 'application/json'},
      body: bulk ? body : JSON.stringify(body)
    });
    const data = await response.json();
    assert.equal(response.status, expected, method + ' ' + path + ' returned ' + response.status);
    return data;
  }
  async function bind(index, is_write_index) {
    const actions = [];
    if (target && target !== index) actions.push({remove: {index: target, alias}});
    if (index) actions.push({add: {index, alias, is_write_index}});
    const result = await send('POST', '_aliases', {actions});
    target = index;
    assert.equal(result.acknowledged, true);
    if (index) {
      const current = await send('GET', '_alias/' + alias);
      assert.deepEqual(current, {[index]: {aliases: {[alias]: {is_write_index}}}});
    }
  }
  const doc = {tag:'first'};
  const required = '?require_alias=true';
  try {
    for (const index of [blue, green]) {
      await send('PUT', index, {mappings:{properties:{tag:{type:'keyword'}}}});
      own.push(index);
    }
    for (const route of ['_alias', '_aliases']) {
      const path = blue + '/' + route + '/' + alias;
      const added = await send('PUT', path);
      target = blue;
      assert.equal(added.acknowledged, true);
      assert.deepEqual(await send('GET', blue + '/_alias/' + alias), {[blue]:{aliases:{[alias]:{}}}});
      for (const [method, is_write_index] of [['POST', true], ['PUT', false]]) {
        assert.equal((await send(method, path, {is_write_index})).acknowledged, true);
        assert.deepEqual(await send('GET', '_alias/' + alias), {[blue]:{aliases:{[alias]:{is_write_index}}}});
      }
      assert.equal((await send('DELETE', path)).acknowledged, true);
      target = undefined;
      const missing = await send('DELETE', path, undefined, 404);
      assert.equal(missing.error.type, 'aliases_not_found_exception');
    }
    // The same binding with the index, the alias or both in the body.
    for (const [method, path, body] of [['PUT', '_alias', {index: blue, alias}], ['PUT', `_alias/${alias}`, {index: blue}], ['POST', `_alias/${alias}`, {index: blue}],
      ['PUT', `_aliases/${alias}`, {index: blue}], ['POST', `_aliases/${alias}`, {index: blue}], ['PUT', `${blue}/_alias`, {alias}], ['PUT', `${blue}/_aliases`, {alias}]]) {
      assert.equal((await send(method, path, {...body, is_write_index: true})).acknowledged, true);
      target = blue;
      assert.deepEqual(await send('GET', '_alias/' + alias), {[blue]: {aliases: {[alias]: {is_write_index: true}}}});
      await send('DELETE', `${blue}/_alias/${alias}`);
      target = undefined;
    }
    await bind(blue, false);
    await send('PUT', alias + '/_doc/1' + required, doc, 400);
    await bind(blue, true);
    await send('PUT', blue + '/_doc/1' + required, doc, 404);
    for (const [method, path] of [['PUT','_doc/1'], ['POST','_doc'], ['PUT','_create/2']]) {
      assert.equal((await send(method, alias + '/' + path + required, doc, 201))._index, blue);
    }
    const updated = await send('POST', alias + '/_update/1' + required, {doc:{tag:'updated'}});
    assert.equal(updated._index, blue);
    const batch = JSON.stringify({index:{_index:alias,_id:'3'}}) + '\n' + JSON.stringify(doc) + '\n';
    const bulk = await send('POST', alias + '/_bulk' + required, batch);
    assert.equal(bulk.errors, false);
    assert.equal(bulk.items[0].index._index, blue);
    assert.equal((await send('DELETE', alias + '/_doc/2'))._index, blue);
    await bind(green, true);
    assert.equal((await send('PUT', alias + '/_doc/1' + required, doc, 201))._index, green);
    assert.deepEqual((await send('GET', blue + '/_doc/1'))._source, {tag:'updated'});
    assert.deepEqual((await send('GET', blue + '/_doc/3'))._source, doc);
    assert.deepEqual((await send('GET', green + '/_doc/1'))._source, doc);
    await send('GET', green + '/_doc/3', undefined, 404);
    await bind();
    await send('PUT', alias + '/_doc/1' + required, doc, 404);
    await send('GET', alias, undefined, 404);
    console.log(port, 'Named alias methods, explicit write flags, required alias, scoped writes, cutover and removal passed');
  } finally {
    if (target) await bind();
    const cleanup = await Promise.allSettled(own.map(index => send('DELETE', index)));
    assert.ok(cleanup.every(row => row.status === 'fulfilled'), 'Test cleanup failed');
  }
}
for (const port of ports) await probe(port);
