// Fixed expectations. Use only disposable, unauthenticated loopback servers.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length === 1 || ports.length === 2, 'Usage: node benchmarks/phrase.mjs PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port)<=65535);
}

const terms = {
  a:'blue boat', b:'boat blue', c:'blue speed boat', d:'blue sky blue',
  e:['blue','boat'], f:'boat sky blue', g:'blue blue', h:'blue', i:'blue fast speed boat',
  j:'blue boat blue', k:'boat blue blue', l:'blue blue boat', m:['blue','blue'], n:['blue boat','blue'],
  o:'blue one two three four five six seven eight boat', p:'blue one two three four five six seven eight nine boat'
};
const phrase = (query,slop) => ({match_phrase:{title:{query,slop}}});
const cases = [
  [{term:{code:'0001'}},'b'],
  [{term:{code:{value:'0001'}}},'b'],
  [{term:{code:{value:'1'}}},''],
  [{term:{rank:{value:0}}},'a'],
  [{term:{price:{value:1.5}}},'b'],
  [{term:{active:{value:false}}},'acegikmo'],
  [{bool:{must:phrase('blue boat',1),filter:{term:{active:{value:true}}}}},'jln'],
  [phrase('blue boat',0),'ajln'],
  [phrase('blue boat',1),'acjln'],
  [phrase('blue boat',2),'abcijkln'],
  [phrase('blue boat',3),'abcfijkln'],
  [phrase('blue boat',8),'abcfijklno'],
  [phrase('blue blue',0),'gkl'],
  [phrase('blue blue',1),'dgjkl'],
  [phrase('blue blue',2),'dgjkl'],
  [phrase('blue blue',8),'dgjkl'],
  [phrase('blue boat blue',0),'j'],
  [{bool:{filter:phrase('BLUE boat',1)}},'acjln']
];

async function probe(port) {
  const name = 'rs-phrase-' + randomUUID();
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
  await send('PUT', '', {mappings:{properties:{title:{type:'text'},rank:{type:'long'},code:{type:'keyword'},price:{type:'double'},active:{type:'boolean'}}}});
  try {
    const rows = Object.entries(terms).flatMap(([id,word],rank) => [
      {index:{_id:id}}, {rank,title:word,code:String(rank).padStart(4,'0'),price:rank+0.5,active:rank%2===1}
    ]);
    assert.equal((await send('POST','/_bulk?refresh=true',rows)).errors,false);
    for(const [query,expected] of cases){
      const result = await send('POST','/_search',{query,sort:[{rank:'asc'}],size:30});
      assert.equal(result.hits.hits.map(item=>item._id).join(''), expected, JSON.stringify(query));
      assert.equal(result.hits.total.value, expected.length);
      assert.equal((await send('POST','/_count',{query})).count,expected.length);
    }
    console.log(port, cases.length, 'phrase and exact ID, order and count checks passed');
  } finally {
    await send('DELETE','');
  }
}
for (const port of ports) await probe(port);
