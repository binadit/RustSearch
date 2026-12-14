// Fixed common cases on disposable loopback servers only. The OpenSearch
// definition approximates this profile for short, precomposed input.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

async function check(port, reference) {
  assert.match(port,/^[1-9][0-9]{0,4}$/);
  const name = 'fold-' + randomUUID();
  const base = 'http://127.0.0.1:' + port + '/' + name;
  async function send(method, path, body, status = 200) {
    const response = await fetch(base + path, {
      method, redirect: 'error', signal: AbortSignal.timeout(30000),
      headers: {'content-type':'application/json'}, body: JSON.stringify(body)
    });
    const data = await response.json();
    assert.equal(response.status,status,method + ' ' + path + ' returned ' + response.status);
    return data;
  }
  const definition = {mappings:{properties:{
    name:{type:'text',analyzer:'rs_fold_v1',fields:{keyword:{type:'keyword'}}},
    plain:{type:'text'}
  }}};
  if (reference) definition.settings = {analysis:{
    tokenizer:{rs_split:{type:'pattern',pattern:'[^\\p{L}\\p{N}]+'}},
    analyzer:{rs_fold_v1:{type:'custom',tokenizer:'rs_split',filter:['lowercase','asciifolding']}}
  }};
  await send('PUT','',definition);
  try {
    const source = {name:'Café Straße',plain:'Café Straße'};
    await send('PUT','/_doc/1',source,201);
    await send('POST','/_refresh');
    const readback = await send('GET','/_mapping');
    assert.equal(readback[name].mappings.properties.name.analyzer,'rs_fold_v1');
    const text = 'Café 🐱 Straße Æro';
    for (const spec of [{field:'name'}, {analyzer:'rs_fold_v1'}]) {
      const {tokens} = await send('POST','/_analyze',{...spec,text});
      assert.deepEqual(tokens.map(t=>[t.token,t.start_offset,t.end_offset,t.position]),
        [['cafe',0,4,0],['strasse',8,14,1],['aero',15,18,2]]);
    }
    const cases = [
      [{match:{name:'CAFE'}},1],
      [{match:{name:'CÁFÈ'}},1],
      [{match:{plain:'cafe'}},0],
      [{match_phrase:{name:'cafe strasse'}},1],
      [{match_bool_prefix:{name:'CAFE strâ'}},1],
      [{term:{'name.keyword':'Café Straße'}},1],
      [{term:{'name.keyword':'Cafe Strasse'}},0],
      [{multi_match:{fields:['name','plain'],query:'CÁFÈ'}},1],
      [{multi_match:{fields:['plain','name'],query:'CÁFÈ'}},1]
    ];
    for (const [query,count] of cases) {
      const {hits} = await send('POST','/_search',{query});
      assert.equal(hits.total.value,count,JSON.stringify(query));
      if (count) assert.deepEqual(hits.hits[0]._source,source);
    }
    console.log(port, 'Folded analysis, mapping, offsets and', cases.length, 'queries passed');
  } finally {
    await send('DELETE','');
  }
}
assert.ok([3,4].includes(process.argv.length), 'Usage: node benchmarks/fold.mjs RUSTSEARCH_PORT [OPENSEARCH_PORT]');
await check(process.argv[2],false);
if (process.argv[3]) await check(process.argv[3],true);
