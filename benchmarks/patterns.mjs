// Fixed common subset. Only use disposable, unauthenticated loopback servers.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length === 1 || ports.length === 2, 'Usage: node benchmarks/patterns.mjs PORT [SECOND_PORT]');
const words = {
  a:'AB-01', b:'AB-1', c:'AB-12a', d:'ab-03', e:'AB-🐱', f:'AB-',
  g:'AB-234', h:'ZAB-01', i:'AB-1A1', j:['AB-01','AB-2'], k:'Åé/42', l:'AB-\n',
  m:'AB.1', n:'AB[2]', o:'AB-*', p:'AB-?', q:'00011', r:'00012'
};
const prefix = word => ({prefix:{word}});
const wildcard = word => ({wildcard:{word}});
const term = word => ({term:{word}});
const all = 'abcefgijlop';
const cases = [
  [prefix('AB-'),all], [prefix({value:'ab-'}),'d'], [prefix('AB-*'),'o'],
  [prefix('AB-?'),'p'], [prefix('AB.'),'m'], [prefix('Åé'),'k'],
  [wildcard('AB-*'),all], [wildcard('AB-***'),all], [wildcard('AB-*?'),'abcegijlop'],
  [wildcard('AB-?'),'bejlop'], [wildcard({value:'AB-??'}),'aj'],
  [wildcard('AB-*1*'),'abcij'], [wildcard('AB-*1*1'),'i'], [wildcard('AB-1*1*'),'i'],
  [wildcard('AB[2]'),'n'], [wildcard('AB.1'),'m'], [wildcard('Å?/4?'),'k'],
  [wildcard('AB-01'),'aj'], [wildcard('AB-0'),''], [wildcard('ab-*'),'d'],
  [{bool:{filter:prefix('AB-'),must_not:wildcard('AB-*1')}},'cefglop'],
  [prefix('0001'),'qr'], [wildcard('0001?'),'qr'], [term('00011'),'q'], [term('00013'),''],
  [{prefix:{title:'blu'}},'q'], [{wildcard:{title:'b?u*'}},'q'], [{prefix:{title:'BLU'}},'']
];

for (const port of ports) {
  assert.ok(/^[1-9][0-9]{0,4}$/.test(port) && +port <= 65535);
  const base = 'http://127.0.0.1:' + port + '/patterns-' + randomUUID();
  async function send(method, path, input) {
    const bulk = Array.isArray(input);
    const response = await fetch(base + path, {
      method, redirect:'error', signal:AbortSignal.timeout(15000),
      headers:{'content-type':bulk ? 'application/x-ndjson' : 'application/json'},
      body:bulk ? input.map(row => JSON.stringify(row) + '\n').join('') : JSON.stringify(input)
    });
    assert.equal(response.status, 200, method + ' ' + path + ' returned ' + response.status);
    return response.json();
  }
  await send('PUT', '', {mappings:{properties:{word:{type:'keyword'},title:{type:'text'}}}});
  try {
    const batch = Object.entries(words).flatMap(([_id,word]) => [{index:{_id}}, {word,title:_id==='q'?'Blue bike':'Black car'}]);
    assert.equal((await send('POST','/_bulk?refresh=true',batch)).errors, false);
    for (const [query, expected] of cases) {
      assert.equal((await send('POST','/_count',{query})).count,expected.length,JSON.stringify(query));
      const {hits} = await send('POST','/_search',{query,size:20});
      assert.equal(hits.total.value,expected.length,JSON.stringify(query));
      assert.equal(hits.hits.map(hit => hit._id).sort().join(''),expected,JSON.stringify(query));
    }
    await send('DELETE','/_doc/a?refresh=true');
    assert.equal((await send('POST','/_count',{query:prefix('AB-0')})).count,1);
    assert.equal((await send('POST','/_count',{query:wildcard('AB-0*')})).count,1);
    console.log(port, cases.length, 'prefix, wildcard and exact control cases plus deletion passed');
  } finally {
    await send('DELETE','');
  }
}
