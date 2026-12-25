// Write block and clone on one or more disposable loopback servers. Creates
// and removes three randomly named indexes on each.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/block.mjs PORT [PORT ...]');
for (const port of ports) assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);

async function probe(port) {
  const index = 'block-' + randomUUID(), copy = index + '-copy', free = index + '-free';
  async function send(method, path, body, expected = 200) {
    const lines = typeof body === 'string';
    const response = await fetch(`http://127.0.0.1:${port}/${path}`, {
      method, redirect: 'error', signal: AbortSignal.timeout(60000),
      headers: {'content-type': lines ? 'application/x-ndjson' : 'application/json'}, body: lines ? body : JSON.stringify(body)
    });
    const data = await response.json();
    assert.equal(response.status, expected, `${method} ${path.replaceAll(index, 'INDEX')} returned ${response.status}: ${JSON.stringify(data).replaceAll(index, 'INDEX').slice(0, 300)}`);
    return data;
  }
  const made = [];
  const rows = async name => (await send('POST', name + '/_mget', {ids: ['1', '2', '3', '4']})).docs.map(({_index, ...row}) => row);
  try {
    // Named here as well, because OpenSearch defaults to one replica.
    await send('PUT', index, {settings: {number_of_shards: 1, number_of_replicas: 0}, mappings: {properties: {n: {type: 'long'}}}});
    made.push(index);
    for (const [id, n, status] of [[1, 1, 201], [2, 2, 201], [3, 3, 201], [2, 20, 200]]) await send('PUT', `${index}/_doc/${id}?refresh=true`, {n}, status);
    await send('DELETE', `${index}/_doc/3?refresh=true`);
    const before = await rows(index);
    assert.ok((await send('GET', index + '/_settings'))[index].settings.index.blocks === undefined);
    assert.deepEqual(await send('PUT', index + '/_block/write'), {acknowledged: true, shards_acknowledged: true, indices: [{name: index, blocked: true}]});
    assert.deepEqual((await send('GET', index + '/_settings'))[index].settings.index.blocks, {write: 'true'});
    const all = {query: {match_all: {}}};
    for (const [method, path, body] of [['PUT', '_doc/1', {n: 9}], ['POST', '_doc', {n: 9}], ['PUT', '_create/9', {n: 9}], ['POST', '_update/1', {doc: {n: 9}}],
      ['DELETE', '_doc/1'], ['POST', '_delete_by_query', all], ['POST', '_update_by_query', all]]) {
      const reply = await send(method, `${index}/${path}`, body, 403);
      const type = reply.error?.type ?? reply.failures[0].cause.type;
      assert.equal(type, 'cluster_block_exception', path);
    }
    const bulk = await send('POST', index + '/_bulk', '{"index":{"_id":"1"}}\n{"n":9}\n{"create":{"_id":"9"}}\n{"n":9}\n{"delete":{"_id":"2"}}\n{"update":{"_id":"4"}}\n{"doc":{"n":9}}\n');
    assert.equal(bulk.errors, true);
    assert.deepEqual(bulk.items.map(item => Object.entries(item)[0]).map(([op, {status, error}]) => [op, status, error.type]),
      ['index', 'create', 'delete', 'update'].map(op => [op, 403, 'cluster_block_exception']));
    assert.deepEqual(await rows(index), before);
    assert.equal((await send('GET', index + '/_count')).count, 2);
    // A copy keeps the block, or drops it on request.
    assert.deepEqual(await send('POST', `${index}/_clone/${copy}`), {acknowledged: true, shards_acknowledged: true, index: copy});
    made.push(copy);
    assert.deepEqual(await send('PUT', `${index}/_clone/${free}`, {settings: {'index.blocks.write': null}}), {acknowledged: true, shards_acknowledged: true, index: free});
    made.push(free);
    for (const name of [copy, free]) assert.deepEqual(await rows(name), before, 'documents, versions and revisions');
    assert.deepEqual((await send('GET', copy + '/_settings'))[copy].settings.index.blocks, {write: 'true'});
    await send('PUT', copy + '/_doc/1', {n: 9}, 403);
    const [first] = before;
    assert.equal((await send('PUT', `${free}/_doc/1?if_seq_no=${first._seq_no}&if_primary_term=${first._primary_term}`, {n: 9}))._version, 2);
    assert.deepEqual(await rows(index), before);
    await send('PUT', `${index}/_clone/${copy}`, undefined, 400);
    for (const body of [{index: {blocks: {write: false}}}, {'index.blocks.write': 'false'}, {settings: {'blocks.write': null}}]) {
      await send('PUT', index + '/_block/write');
      assert.equal((await send('PUT', index + '/_settings', body)).acknowledged, true);
      await send('PUT', index + '/_doc/1', {n: 9});
    }
    await send('PUT', index + '/_settings', {'index.no_such_setting': 1}, 400);
    // Without the block there is no clone.
    const refused = await fetch(`http://127.0.0.1:${port}/${index}/_clone/${index}-never`, {method: 'POST', signal: AbortSignal.timeout(60000)});
    const {error} = await refused.json();
    assert.deepEqual([refused.ok, error.type], [false, 'illegal_state_exception']);
    console.log(`${port} write block and clone passed: 11 refused writes, 2 exact copies and 3 ways to remove the block (clone without a block: HTTP ${refused.status})`);
  } finally {
    for (const name of made.reverse()) await send('DELETE', name);
  }
}
for (const port of ports) await probe(port);
