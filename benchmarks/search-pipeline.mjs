// Named filter_query only. Never read or edit other pipeline definitions.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/search-pipeline.mjs PORT [PORT ...]');
for (const port of ports) assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);

async function probe(port) {
  const name = 'filter-' + randomUUID();
  const pipeline = '/_search/pipeline/' + name;
  const index = '/records-' + randomUUID();
  const search = index + '/_search?search_pipeline=' + name;
  async function send(method, path, body, expected = 200) {
    const response = await fetch('http://127.0.0.1:' + port + path, {
      method, redirect: 'error', signal: AbortSignal.timeout(15000),
      headers: {'content-type': 'application/json'}, body: JSON.stringify(body)
    });
    const data = await response.json();
    assert.equal(response.status, expected, method + ' ' + path + ' returned ' + response.status);
    return data;
  }
  const definition = team => ({request_processors: [{filter_query: {query: {term: {team}}}}]});
  const mappings = {properties: {team: {type: 'keyword'}, state: {type: 'keyword'}}};
  await send('PUT', index, {mappings});
  try {
    for (const [id, team, state] of [['1','east','new'], ['2','east','old'], ['3','west','new']]) {
      await send('PUT', index + '/_doc/' + id + '?refresh=true', {team, state}, 201);
    }
    await send('PUT', pipeline, definition('east'));
    try {
      assert.deepEqual((await send('GET', pipeline))[name], definition('east'));
      const recent = {term: {state: 'new'}};
      const cases = [
        [{}, ['1','2']],
        [{match_all: {}}, ['1','2']],
        [{term: {team: 'west'}}, []],
        [{bool: {must_not: recent}}, ['2']],
        [{bool: {should: [recent]}}, ['1']],
        [{bool: {should: [recent], minimum_should_match: 0}}, ['1']],
        [{bool: {must: {match_all: {}}, should: [recent]}}, ['1','2']],
        [{bool: {filter: recent}}, ['1']]
      ];
      for (const [query, expected] of cases) {
        const body = Object.keys(query).length ? {query} : {};
        body.aggs = {teams: {terms: {field: 'team'}}};
        const {hits, aggregations} = await send('POST', search, body);
        assert.equal(hits.total.value, expected.length);
        assert.deepEqual(hits.hits.map(hit => hit._id).sort(), expected);
        assert.deepEqual(aggregations.teams.buckets.map(b => [b.key, b.doc_count]),
          expected.length ? [['east', expected.length]] : []);
      }
      assert.equal((await send('GET', index + '/_search')).hits.total.value, 3);
      await send('PUT', pipeline, definition('west'));
      assert.deepEqual((await send('GET', search)).hits.hits.map(hit => hit._id), ['3']);
    } finally {
      await send('DELETE', pipeline);
    }
    await send('GET', search, undefined, 400);
    console.log(port, 'Named search pipeline passed: 8 searches with buckets, replacement and deletion');
  } finally {
    await send('DELETE', index);
  }
}
for (const port of ports) await probe(port);
