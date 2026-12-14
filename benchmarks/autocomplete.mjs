// Fixed expectations. Use only disposable, unauthenticated loopback servers.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length === 1 || ports.length === 2, 'Usage: node benchmarks/autocomplete.mjs PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port)<=65535);
}

const terms = {
  a:'Black printer', b:'Printer black', c:'Black ink', d:'Blue print',
  e:'Blackbird print', f:'Black printed printer', g:'Print', h:'Café printing',
  i:'Café filters', j:'Blackberry ink', k:'Black', l:'Printer cable'
};
const prefix = (query, operator, field='title') => ({
  match_bool_prefix: {[field]: operator ? {query, operator} : query}
});
const cases = [
  [prefix('PRIN'), 'abdefghl'],
  [prefix('PrInT'), 'abdefghl'],
  [prefix('PrInT '), 'deg'],
  [prefix('black print.','and'), ''],
  [prefix('printer black ','and'), 'abf'],
  [prefix('black prin'), 'abcdefghkl'],
  [prefix('black prin','or'), 'abcdefghkl'],
  [prefix('black prin','and'), 'abf'],
  [prefix('black prin ','and'), ''],
  [prefix('printer bla','and'), 'abf'],
  [prefix('prin bla','and'), ''],
  [prefix('black missing','or'), 'abcfk'],
  [prefix('black missing','and'), ''],
  [prefix('CAFÉ pr','AND'), 'h'],
  [prefix('cafe pr','and'), ''],
  [prefix('Black p',undefined,'word'), 'af'],
  [prefix('black p',undefined,'word'), ''],
  [prefix('Black',undefined,'word'), 'acefjk'],
  [{bool:{must:prefix('pri'),filter:{range:{rank:{lt:4}}}}},'abd'],
  [{bool:{filter:prefix('black pri','and')}},'abf'],
  [{bool:{must_not:prefix('pri')}},'cijk'],
  [{term:{word:'Black'}},'k']
];

async function probe(port) {
  const name = 'rs-autocomplete-' + randomUUID();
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
    console.log(port, cases.length, 'autocomplete and exact ID, order and count checks passed');
  } finally {
    await send('DELETE','');
  }
}
for (const port of ports) await probe(port);
