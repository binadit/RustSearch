// Fixed expectations independent of both engines. Run on disposable loopback instances.
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';

const documents = [
  {group: 'one', lines: [{cents: [-4, null, 2, 2]}, {cents: 12}], score: 2.5},
  {group: 'one', lines: {cents: 3}, score: [null, -1.25, 2.5]},
  {group: 'one', lines: {cents: null}, score: []},
  {group: 'two', lines: {cents: 100}, score: 99.5},
  {group: 'two'}
];
const empty = {count: 0, min: null, max: null, sum: 0, avg: null};
const trials = [
  [{term: {group: 'one'}}, 3,
    {count: 5, min: -4, max: 12, sum: 15, avg: 3},
    {count: 3, min: -1.25, max: 2.5, sum: 3.75, avg: 1.25}],
  [{range: {'lines.cents': {lt: 0}}}, 1,
    {count: 4, min: -4, max: 12, sum: 12, avg: 3},
    {count: 1, min: 2.5, max: 2.5, sum: 2.5, avg: 2.5}],
  [{ids: {values: ['2', '4']}}, 2, empty, empty],
  [{term: {group: 'none'}}, 0, empty, empty]
];

async function run(port) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(+port <= 65535);
  const base = 'http://127.0.0.1:' + port + '/metrics-' + randomUUID();
  async function request(method, path, body) {
    const bulk = typeof body === 'string';
    const response = await fetch(base + path, {
      method, redirect: 'error', signal: AbortSignal.timeout(30000),
      headers: {'content-type': bulk ? 'application/x-ndjson' : 'application/json'},
      body: bulk ? body : JSON.stringify(body)
    });
    const data = await response.json();
    assert.ok(response.ok, method + ' ' + path + ' ' + JSON.stringify(data));
    return data;
  }
  await request('PUT', '', {mappings: {properties: {
    group: {type: 'keyword'}, lines: {properties: {cents: {type: 'long'}}}, score: {type: 'double'}
  }}});
  try {
    const batch = documents.flatMap((source, i) => [{index: {_id: String(i)}}, source]);
    const written = await request('POST', '/_bulk?refresh=true', batch.map(v => JSON.stringify(v)).join('\n') + '\n');
    assert.equal(written.errors, false);
    for (const [query, matches, cents, score] of trials) {
      const aggs = {};
      const expected = {};
      for (const [field, values] of [['lines.cents', cents], ['score', score]]) {
        for (const kind of ['stats', 'min', 'max', 'sum', 'avg', 'value_count']) {
          const key = field.replace('.', '_') + '_' + kind;
          aggs[key] = {[kind]: {field}};
          expected[key] = kind === 'stats' ? values : {value: values[kind === 'value_count' ? 'count' : kind]};
        }
      }
      const result = await request('POST', '/_search', {query, aggs, from: 1, size: matches > 1 ? 1 : 0});
      assert.equal(result.hits.total.value, matches);
      assert.deepEqual(result.aggregations, expected);
    }
    console.log(port, 'OK: 4 filtered queries, 48 numeric aggregations');
  } finally {
    await request('DELETE', '');
  }
}
assert.ok(process.argv.length >= 3, 'Usage: node benchmarks/metrics.mjs PORT [SECOND_PORT]');
for (const port of process.argv.slice(2)) await run(port);
