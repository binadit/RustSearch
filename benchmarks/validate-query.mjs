// Compare query validation on disposable indexes of loopback servers. Every
// expectation is fixed here, so the same run must pass on RustSearch and on
// the OpenSearch 3.9.0 reference.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/validate-query.mjs PORT [SECOND_PORT]');
const shards = {total: 1, successful: 1, failed: 0};
const valid = [
  undefined,
  {query: {match_all: {}}},
  {query: {term: {k: 'a'}}},
  {query: {terms: {k: ['a', 'b']}}},
  {query: {match: {t: 'bike'}}},
  {query: {match_phrase: {t: 'red bike'}}},
  {query: {prefix: {k: 'a'}}},
  {query: {range: {n: {gte: 1, lt: 5}}}},
  {query: {exists: {field: 'n'}}},
  {query: {bool: {must: [{match: {t: 'red'}}], filter: [{term: {k: 'a'}}], must_not: [{term: {n: 2}}]}}}
];
// Refused while reading the request, before any index is asked.
const malformed = [
  {query: {nope: {}}},
  {query: {term: {k: 'a'}}, size: 1},
  {query: {bool: {perhaps: []}}},
  {query: {range: {n: {above: 1}}}},
  {query: {term: {k: 'a'}, match_all: {}}},
  '{"query":',
  '[]'
];
// Refused by the mapping of the index.
const mismatched = [{query: {term: {n: 'word'}}}, {query: {range: {n: {gte: 'word'}}}}];
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port) <= 65535);
  const root = 'http://127.0.0.1:' + port;
  const name = 'validate-' + randomUUID();
  async function send(method, path, body) {
    const response = await fetch(root + path, {
      method, redirect: 'error', signal: AbortSignal.timeout(15000),
      headers: {'Content-Type': 'application/json'},
      body: body === undefined || typeof body === 'string' ? body : JSON.stringify(body)
    });
    return {status: response.status, data: await response.json()};
  }
  const created = await send('PUT', '/' + name, {
    settings: {number_of_shards: 1, number_of_replicas: 0},
    mappings: {properties: {k: {type: 'keyword'}, n: {type: 'long'}, t: {type: 'text'}}}
  });
  assert.equal(created.status, 200, JSON.stringify(created));
  try {
    const path = `/${name}/_validate/query`;
    assert.ok((await send('PUT', `/${name}/_doc/1`, {k: 'a', n: 1, t: 'red bike'})).status < 300);
    const label = body => `${port} ${JSON.stringify(body)}`;
    for (const body of valid) {
      assert.deepEqual(await send('POST', path, body), {status: 200, data: {_shards: shards, valid: true}}, label(body));
      const why = await send('POST', path + '?explain=true', body);
      assert.deepEqual([why.status, why.data.valid, why.data._shards], [200, true, shards], label(body));
      assert.deepEqual(why.data.explanations.map(row => [row.index, row.valid]), [[name, true]], label(body));
    }
    for (const body of malformed) {
      assert.deepEqual(await send('POST', path, body), {status: 200, data: {valid: false}}, label(body));
      const why = await send('POST', path + '?explain=true', body);
      assert.deepEqual([why.status, why.data.valid, typeof why.data.error], [200, false, 'string'], label(body));
    }
    for (const body of mismatched) {
      assert.deepEqual(await send('POST', path, body), {status: 200, data: {_shards: shards, valid: false}}, label(body));
      const why = await send('POST', path + '?explain=true', body);
      const [row] = why.data.explanations;
      assert.deepEqual([why.status, row.index, row.valid, typeof row.error], [200, name, false, 'string'], label(body));
    }
    assert.deepEqual(await send('GET', path), {status: 200, data: {_shards: shards, valid: true}});
    for (const method of ['GET', 'POST']) {
      const all = await send(method, '/_validate/query');
      assert.deepEqual([all.status, all.data.valid, all.data._shards.failed], [200, true, 0]);
      assert.ok(all.data._shards.total >= 1);
    }
    // No body asks for every document, an empty object is a mistake.
    for (const options of ['', '?explain=true']) {
      const empty = await send('POST', path + options, {});
      assert.deepEqual([empty.status, empty.data.error.type, empty.data.error.reason],
        [400, 'action_request_validation_exception', 'Validation Failed: 1: query cannot be null;']);
    }
    const missing = await send('GET', `/missing-${randomUUID()}/_validate/query`);
    assert.deepEqual([missing.status, missing.data.error.type], [404, 'index_not_found_exception']);
    assert.equal((await send('GET', path + '?explain=maybe')).status, 400);
    console.log(port, `query validation of ${valid.length} accepted and ${malformed.length + mismatched.length} refused queries passed`);
  } finally {
    assert.equal((await send('DELETE', '/' + name)).status, 200);
  }
}
