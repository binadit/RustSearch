// Close and open an index on one or more disposable loopback servers.
// Creates and removes two randomly named indexes on each.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/closed.mjs PORT [PORT ...]');
for (const port of ports) assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);

async function probe(port) {
  const index = 'closed-' + randomUUID(), other = index + '-other';
  async function send(method, path, body, expected = 200) {
    const lines = typeof body === 'string';
    const response = await fetch(`http://127.0.0.1:${port}/${path}`, {
      method, redirect: 'error', signal: AbortSignal.timeout(60000),
      headers: {'content-type': lines ? 'application/x-ndjson' : 'application/json'}, body: lines ? body : JSON.stringify(body)
    });
    const text = await response.text();
    assert.equal(response.status, expected, `${method} ${path.replaceAll(index, 'INDEX')} returned ${response.status}: ${text.replaceAll(index, 'INDEX').slice(0, 300)}`);
    return text ? JSON.parse(text) : null;
  }
  const made = [];
  const rows = async () => (await send('POST', index + '/_mget', {ids: ['1', '2', '3', '4']})).docs;
  const all = {query: {match_all: {}}};
  try {
    for (const name of [index, other]) {
      // Named here as well, because OpenSearch defaults to one replica.
      await send('PUT', name, {settings: {number_of_shards: 1, number_of_replicas: 0}, mappings: {properties: {n: {type: 'long'}}}});
      made.push(name);
      for (const [id, n, status] of [[1, 1, 201], [2, 2, 201], [3, 3, 201], [2, 20, 200]]) await send('PUT', `${name}/_doc/${id}?refresh=true`, {n}, status);
      await send('DELETE', `${name}/_doc/3?refresh=true`);
    }
    const before = await rows();
    assert.deepEqual(await send('POST', index + '/_close'), {acknowledged: true, shards_acknowledged: true, indices: {[index]: {closed: true}}});
    assert.deepEqual(await send('POST', index + '/_close'), {acknowledged: true, shards_acknowledged: false, indices: {}});
    for (const [method, path, body] of [['POST', '_search', all], ['POST', '_count', all], ['GET', '_doc/1'], ['PUT', '_doc/9', {n: 9}],
      ['POST', '_update/1', {doc: {n: 9}}], ['DELETE', '_doc/1'], ['POST', '_refresh'], ['POST', '_delete_by_query', all]]) {
      assert.equal((await send(method, `${index}/${path}`, body, 400)).error.type, 'index_closed_exception', path);
    }
    const {docs} = await send('POST', '_mget', {docs: [{_index: index, _id: '1'}, {_index: other, _id: '1'}]});
    assert.deepEqual([docs[0].error.type, docs[1].found], ['index_closed_exception', true]);
    const {responses} = await send('POST', '_msearch', [{index}, all, {index: other}, all].map(row => JSON.stringify(row) + '\n').join(''));
    assert.deepEqual([responses[0].error.type, responses[0].status, responses[1].status], ['index_closed_exception', 400, 200]);
    await send('HEAD', index);
    assert.equal((await send('PUT', index, {mappings: {properties: {n: {type: 'long'}}}}, 400)).error.type, 'resource_already_exists_exception');
    assert.deepEqual((await send('GET', '_resolve/index/' + index)).indices, [{name: index, attributes: ['closed']}]);
    for (let round = 0; round < 2; round++) assert.deepEqual(await send('POST', index + '/_open'), {acknowledged: true, shards_acknowledged: true});
    assert.deepEqual(await rows(), before, 'documents, versions and revisions');
    await send('PUT', `${index}/_doc/1?if_seq_no=${before[0]._seq_no}&if_primary_term=${before[0]._primary_term}`, {n: 9});
    // A closed index can be removed.
    await send('POST', index + '/_close');
    await send('DELETE', index);
    made.splice(made.indexOf(index), 1);
    for (const action of ['_close', '_open']) assert.equal((await send('POST', `${index}/${action}`, undefined, 404)).error.type, 'index_not_found_exception');
    assert.equal((await send('GET', other + '/_count')).count, 2);
    console.log(port, 'Close and open passed: 8 refused operations, per-item errors, name kept, documents and revisions unchanged');
  } finally {
    for (const name of made) await send('DELETE', name);
  }
}
for (const port of ports) await probe(port);
