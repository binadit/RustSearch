// Fixed common cases on disposable loopback servers only. Compare scores
// within float precision and never treat suggestions as verified hits.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const trials = [
  ['COFEE', {}, [['coffee',2,0.8],['coffer',1,0.6]]],
  ['cofee',{max_edits:1},[['coffee',2,0.8]]],
  ['coffee',{},[]],
  ['fee',{},[]],
  ['cafe',{},[['café',1,0.75]]],
  ['coffe',{size:2},[['coffee',2,0.8],['coffer',1,0.8]]],
  ['coffre',{max_edits:1,prefix_length:2},[['coffee',2,5/6],['coffer',1,5/6]]],
  ['cofefe',{suggest_mode:'missing'},[['coffee',2,5/6],['coffer',1,2/3]]]
];

async function probe(port) {
  assert.match(port,/^[1-9][0-9]{0,4}$/);
  const base = 'http://127.0.0.1:' + port + '/suggest-' + randomUUID();
  async function send(method, path, body, status = 200) {
    const response = await fetch(base + path, {
      method, redirect: 'error', signal: AbortSignal.timeout(30000),
      headers: {'content-type':'application/json'}, body: JSON.stringify(body)
    });
    const data = await response.json();
    assert.equal(response.status,status,method + ' ' + path + ' returned ' + response.status);
    return data;
  }
  await send('PUT','',{mappings:{properties:{label:{type:'text'}}}});
  try {
    for (const [id,label] of ['coffee coffee coffin','coffee','coffer coffers','free','café'].entries()) {
      await send('PUT','/_doc/' + id,{label},201);
    }
    await send('POST','/_refresh');
    for (const [text,settings,expected] of trials) {
      const result = await send('POST','/_search',{size:0,suggest:{typo:{text,term:{field:'label',...settings}}}});
      assert.equal(result.hits.total.value,0);
      assert.deepEqual(result.hits.hits,[]);
      const [entry] = result.suggest.typo;
      assert.equal(entry.text,text.toLowerCase());
      assert.equal(entry.offset,0);
      assert.equal(entry.length,text.length);
      assert.equal(entry.options.length,expected.length,text);
      for (const [i,[word,freq,score]] of expected.entries()) {
        const option = entry.options[i];
        assert.equal(option.text,word,text);
        assert.equal(option.freq,freq);
        assert.ok(Math.abs(option.score - score) < 1e-6);
      }
    }
    console.log(port, trials.length, 'single-word suggestions, scores and frequency checks passed');
  } finally {
    await send('DELETE','');
  }
}
assert.ok(process.argv.length >= 3, 'Usage: node benchmarks/suggest.mjs PORT [SECOND_PORT]');
for (const port of process.argv.slice(2)) await probe(port);
