// Fixed thresholds over one independently specified document per prefix length.
// Only for disposable loopback instances. The unique index is removed on exit.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length === 1 || ports.length === 2, 'Usage: node benchmarks/minimum.mjs PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port) <= 65535);
}

const words = 'blue wool winter coat men rain hood fleece zip pocket'.split(' ');
// [number of clauses, rule, minimum matching tokens required]
const cases = [
  [5, 2, 2], [5, '2', 2], [5, -2, 3], [5, '-1', 4],
  [5, '75%', 3], [5, '-25%', 4], [4, '75%', 3], [4, '-25%', 3],
  [5, '100%', 5], [5, '0%', 1], [5, '-100%', 1], [5, -6, 1],
  [2, '2<-25% 9<-3', 2], [3, '2<-25% 9<-3', 3],
  [8, '2<-25% 9<-3', 6], [9, '2<-25% 9<-3', 7], [10, '2<-25% 9<-3', 7],
  [4, '2<75%', 3], [5, '3<2', 2]
];

async function probe(port) {
  const name = 'rs-minimum-' + randomUUID();
  const base = 'http://127.0.0.1:' + port + '/' + name;
  async function send(method, path, input) {
    const bulk = Array.isArray(input);
    const response = await fetch(base + path, {
      method, redirect: 'error', signal: AbortSignal.timeout(15000),
      headers: {'content-type': bulk ? 'application/x-ndjson' : 'application/json'},
      body: bulk ? input.map(row => JSON.stringify(row) + '\n').join('') : JSON.stringify(input)
    });
    const data = await response.json();
    assert.equal(response.status, 200, method + ' ' + path + ' ' + JSON.stringify(data.error));
    return data;
  }
  await send('PUT', '', {mappings:{properties:{title:{type:'text'},rank:{type:'long'}}}});
  let checks = 0;
  try {
    const ids = Array.from({length: words.length + 1}, (_,i) => i);
    const rows = ids.flatMap(rank => [
      {index:{_id:String(rank)}}, {rank,title:words.slice(0,rank).join(' ') || 'other'}
    ]);
    assert.equal((await send('POST','/_bulk?refresh=true',rows)).errors,false);
    async function check(query,needed) {
      const expected = ids.filter(x => x >= needed).map(String);
      const result = await send('POST','/_search',{query,sort:[{rank:'asc'}],size:20});
      assert.deepEqual(result.hits.hits.map(item=>item._id), expected, JSON.stringify(query));
      assert.equal(result.hits.total.value, expected.length);
      assert.equal((await send('POST','/_count',{query})).count,expected.length);
      checks++;
    }
    for (const [n,rule,needed] of cases) {
      const tokens = words.slice(0,n);
      const should = tokens.map(title => ({match:{title}}));
      const bool = {bool:{should,minimum_should_match:rule}};
      const match = {match:{title:{query:tokens.join(' '), minimum_should_match:rule}}};
      await check(bool,needed);
      await check(match,needed);
    }
    const all={match_all:{}};
    const term={match:{title:'blue'}};
    for (const [query,needed] of [
      [{bool:{should:term,minimum_should_match:2}},12],
      [{bool:{filter:all,minimum_should_match:1}},12],
      [{bool:{minimum_should_match:2}},0],
      [{bool:{filter:all,should:term,minimum_should_match:'0%'}},0],
      [{bool:{filter:all,should:term,minimum_should_match:'-1%'}},1],
      [{match:{title:{query:'blue wool',minimum_should_match:3}}},12],
      [{match:{title:{query:'blue',minimum_should_match:2}}},1],
      [{match:{title:{query:'...',minimum_should_match:'50%'}}},12]
    ]) {
      await check(query,needed);
    }
    console.log(port, checks, 'minimum_should_match ID, order and count checks passed');
  } finally {
    await send('DELETE','');
  }
}
for (const port of ports) await probe(port);
