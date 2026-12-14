// Disposable loopback targets only. Each alias and its indexes use a random prefix.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/rollover.mjs PORT [PORT ...]');
for (const port of ports) assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);

async function probe(port, automatic) {
  const alias = 'active-' + randomUUID();
  const blue = alias + (automatic ? '-009' : '-blue');
  const green = alias + (automatic ? '-000010' : '-green');
  const own = [];
  let attached = false;
  async function send(method, path, body, expected = 200) {
    const headers = {'content-type': 'application/json'};
    if (path.includes('/_rollover') && !path.includes('dry_run=true')) {
      headers['x-rustsearch-single-target'] = 'true';
    }
    const response = await fetch('http://127.0.0.1:' + port + '/' + path, {
      method, redirect: 'error', signal: AbortSignal.timeout(15000), headers,
      body: JSON.stringify(body)
    });
    const data = await response.json();
    assert.equal(response.status, expected, method + ' ' + path + ' returned ' + response.status);
    return data;
  }
  const mappings = {properties: {tag: {type: 'keyword'}}};
  const path = alias + '/_rollover' + (automatic ? '' : '/' + green);
  try {
    await send('PUT', blue, {mappings});
    own.push(blue);
    await send('POST', '_aliases', {actions: [{add: {index: blue, alias, is_write_index: true}}]});
    attached = true;
    await send('PUT', alias + '/_doc/a?require_alias=true', {tag: 'old'}, 201);
    await send('POST', blue + '/_refresh');
    if (!automatic) {
      const badName = await send('POST', alias + '/_rollover?dry_run=true', {mappings}, 400);
      assert.equal(badName.error.type, 'illegal_argument_exception');
    }
    const exists = await send('POST', alias + '/_rollover/' + blue + '?dry_run=true', {mappings}, 400);
    assert.equal(exists.error.type, 'resource_already_exists_exception');
    for (const [max_docs, dry_run] of [[2, false], [1, true], [1, false]]) {
      const rolled = max_docs === 1 && !dry_run;
      const result = await send('POST', path + '?dry_run=' + dry_run, {conditions: {max_docs}, mappings});
      if (result.rolled_over) {
        assert.equal(result.new_index, green);
        own.push(green);
      }
      assert.deepEqual(result, {
        old_index: blue, new_index: green, conditions: {['[max_docs: ' + max_docs + ']']: max_docs === 1},
        dry_run, rolled_over: rolled, acknowledged: rolled, shards_acknowledged: rolled
      });
      if (!rolled) await send('GET', green + '/_mapping', undefined, 404);
    }
    const bindings = await send('GET', '_alias/' + alias);
    assert.equal(bindings[green].aliases[alias].is_write_index, true);
    if (bindings[blue]) assert.equal(bindings[blue].aliases[alias].is_write_index, false);
    const written = await send('PUT', alias + '/_doc/b?require_alias=true', {tag:'new'}, 201);
    assert.equal(written._index, green);
    assert.deepEqual((await send('GET', blue + '/_doc/a'))._source, {tag:'old'});
    await send('GET', green + '/_doc/a', undefined, 404);
    if (automatic) {
      const expected = alias + '-000011';
      const preview = await send('POST', path + '?dry_run=true', {mappings});
      assert.equal(preview.old_index, green);
      assert.equal(preview.new_index, expected);
      await send('PUT', expected, {mappings});
      own.push(expected);
      for (const dry_run of [true, false]) {
        const conflict = await send('POST', path + '?dry_run=' + dry_run, {mappings}, 400);
        assert.equal(conflict.error.type, 'resource_already_exists_exception');
      }
      assert.equal((await send('GET', '_alias/' + alias))[green].aliases[alias].is_write_index, true);
    }
    console.log(port, automatic ? 'Numbered' : 'Explicit', 'rollover: threshold, dry run and write switch passed. Alias read targets:', Object.keys(bindings).length);
  } finally {
    if (attached) {
      const bindings = await send('GET', '_alias/' + alias);
      const actions = own.filter(index => bindings[index]).map(index => ({remove: {index, alias}}));
      if (actions.length) await send('POST', '_aliases', {actions});
    }
    for (const index of own) await send('DELETE', index);
  }
}
for (const port of ports) {
  await probe(port, false);
  await probe(port, true);
}
