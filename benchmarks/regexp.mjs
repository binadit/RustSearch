// Fixed common subset. Only use disposable, unauthenticated loopback servers.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length === 1 || ports.length === 2, 'Usage: node benchmarks/regexp.mjs PORT [SECOND_PORT]');
const words = {
  a:'AB-01', b:'AB-2', c:'AB-12a', d:'ab-03', e:'AB-🐱', f:'AB-',
  g:'AB-234', h:'ZAB-01', i:'AB-1A1', j:['AB-01','AB-2'], k:'Åé/42', l:'AB-\n'
};
const regexp = word => ({regexp:{word}});
const cases = [
  [regexp('AB-01'), 'aj'], [regexp('AB-0'), ''], [regexp('AB-.'), 'bejl'],
  [regexp('AB-[0-9]+'), 'abgj'], [regexp('AB-[0-9][0-9]'), 'aj'],
  [regexp('AB-.*'), 'abcefgijl'], [regexp('AB-.*1'), 'aij'],
  [regexp('AB-.*[0-9]'), 'abgij'], [regexp('AB-.*[a-z]+'), 'c'],
  [regexp('AB-[0-9]+[A-Z]+[0-9]+'), 'i'], [regexp('AB-[0-9]+[0-9]+'), 'agj'],
  [regexp('Åé/[0-9]+'), 'k'], [regexp('ab-.*'), 'd'],
  [regexp({value:'AB-.*A1'}), 'i'],
  [{bool:{filter:regexp('AB-[0-9]+'), must_not:{term:{word:'AB-01'}}}}, 'bg']
];

for (const port of ports) {
  assert.ok(/^[1-9][0-9]{0,4}$/.test(port) && +port <= 65535);
  const base = 'http://127.0.0.1:' + port + '/regexp-' + randomUUID();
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
  await send('PUT', '', {mappings:{properties:{word:{type:'keyword'}}}});
  try {
    const batch = Object.entries(words).flatMap(([_id,word]) => [{index:{_id}}, {word}]);
    assert.equal((await send('POST','/_bulk?refresh=true',batch)).errors, false);
    for (const [query, expected] of cases) {
      const {hits} = await send('POST','/_search',{query,size:20});
      assert.equal(hits.total.value,expected.length,JSON.stringify(query));
      assert.equal(hits.hits.map(hit => hit._id).sort().join(''),expected,JSON.stringify(query));
    }
    console.log(port, cases.length, 'whole-keyword regexp checks passed');
  } finally {
    await send('DELETE','');
  }
}
