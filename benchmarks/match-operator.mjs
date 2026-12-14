// Fixed expectations. Use only disposable, unauthenticated loopback servers.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length === 1 || ports.length === 2, 'Usage: node benchmarks/match-operator.mjs PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port)<=65535);
}

const terms = {
  a:'Blueberry blue-blue blue.', b:'BOAT BLUE', c:'Boat', d:'other', e:'red boat blue'
};
const match = (query, operator, minimum_should_match, field='title') =>
  ({match: {[field]: {query, operator, minimum_should_match}}});
const q = 'boat blue';
const simple = {match: {title:q}};
const cases = [
  [simple, 'abce'],
  [match(q), 'abce'],
  [match(q,'oR'), 'abce'],
  [match(q,'AND'), 'be'],
  [match(q,'aNd',0), 'be'],
  [match(q,'and',1), ''],
  [match(q,'and',2), ''],
  [match(q,'and','100%'), 'be'],
  [match(q,'and','-25%'), 'be'],
  [match(q,'and','1<75%'), 'be'],
  [match(q,'or',0), 'abce'],
  [match(q,'or',1), 'abce'],
  [match(q,'or',2), 'be'],
  [match(q,'or',3), ''],
  [match(q,'or','100%'), 'be'],
  [match(q,'or','-25%'), 'be'],
  [match(q,'or','1<75%'), 'abce'],
  [match('boat','and',3),'bce'],
  [match('boat','or',3),'bce'],
  [match('boat boat blue','or',2),'bce'],
  [match('boat boat blue','or',3),'be'],
  [match('...','or'),''],
  [match('BOAT BLUE','or',3,'word'),'b'],
  [match(' BOAT BLUE ','and',0,'word'),''],
  [{match:{word:'boat blue'}},''],
  [{term:{word:'BOAT BLUE'}},'b'],
  [{bool:{must:simple,filter:{range:{rank:{lt:3}}},must_not:{term:{word:'Boat'}}}},'ab'],
  [{bool:{filter:[simple,{term:{word:'other'}}]}},''],
  [{bool:{must_not:simple}},'d']
];

async function probe(port) {
  const name = 'rs-match-' + randomUUID();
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
      {index:{_id:id}}, {rank,word,title:word}
    ]);
    assert.equal((await send('POST','/_bulk?refresh=true',rows)).errors,false);
    for(const [query,expected] of cases){
      const result = await send('POST','/_search',{query,sort:[{rank:'asc'}],size:30});
      assert.equal(result.hits.hits.map(item=>item._id).join(''), expected, JSON.stringify(query));
      assert.equal(result.hits.total.value, expected.length);
      assert.equal((await send('POST','/_count',{query})).count,expected.length);
    }
    console.log(port, cases.length, 'match operator and exact ID, order and count checks passed');
  } finally {
    await send('DELETE','');
  }
}
for (const port of ports) await probe(port);
