// Fixed expectations. Use only disposable, unauthenticated loopback servers.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length === 1 || ports.length === 2, 'Usage: node benchmarks/fuzzy.mjs PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port)<=65535);
}

const terms = {
  a:'boat', b:'boot', c:'bot', d:'boast', e:'bota', f:'goat', g:'goats', h:'BOAT',
  i:'böat', j:'book', k:'böta', l:'café', m:'cafe', n:'caféine', o:'cat', p:'bat',
  q:'a', r:'b', s:'ab'
};

const fuzzy = (field,value,fuzziness,extra={}) => ({fuzzy:{[field]:{value,fuzziness,...extra}}});
const cases = [
  [{term:{word:'boat'}},'a'],
  [fuzzy('word','boat',0),'a'],
  [fuzzy('word','boat',1),'abcdefip'],
  [fuzzy('word','boat',1,{transpositions:false}),'abcdfip'],
  [fuzzy('word','boat',1,{prefix_length:1}),'abcdeip'],
  [fuzzy('word','boat',1,{prefix_length:2}),'abcde'],
  [fuzzy('word','boat',1,{prefix_length:3}),'ad'],
  [fuzzy('word','boat',1,{prefix_length:4}),'a'],
  [fuzzy('word','boat',2,{prefix_length:1}),'abcdeijkp'],
  [fuzzy('word','boat',2,{prefix_length:2,transpositions:false}),'abcdej'],
  [fuzzy('word','café',1),'lm'],
  [fuzzy('word','café',1,{prefix_length:4}),'l'],
  [fuzzy('word','böat',1,{prefix_length:2}),'ik'],
  [fuzzy('title','boat',1),'abcdefhip'],
  [fuzzy('title','BOAT',1),''],
  [fuzzy('word','boat',1,{max_expansions:8}),'abcdefip'],
  [fuzzy('word','a',1),'qrs'],
  [fuzzy('word','ab',1),'qrs'],
  [{bool:{filter:[fuzzy('word','boat',1),{term:{word:'boast'}}]}},'d']
];

async function probe(port) {
  const name = 'rs-fuzzy-' + randomUUID();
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
  await send('PUT', '', {mappings:{properties:{title:{type:'text'},word:{type:'keyword'},rank:{type:'long'}}}});
  try {
    const rows = Object.entries(terms).flatMap(([id,word],rank) => [
      {index:{_id:id}}, {rank,word,title:'blue '+word}
    ]);
    assert.equal((await send('POST','/_bulk?refresh=true',rows)).errors,false);
    for(const [query,expected] of cases){
      const result = await send('POST','/_search',{query,sort:[{rank:'asc'}],size:30});
      assert.equal(result.hits.hits.map(item=>item._id).join(''), expected, JSON.stringify(query));
      assert.equal(result.hits.total.value, expected.length);
      assert.equal((await send('POST','/_count',{query})).count,expected.length);
    }
    console.log(port, cases.length, 'fuzzy and exact ID, order and count checks passed');
  } finally {
    await send('DELETE','');
  }
}
for (const port of ports) await probe(port);
