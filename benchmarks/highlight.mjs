// Fixed expectations. Use only disposable, unauthenticated loopback servers.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const docs = [
  {title:'🚤 Café & BLUE <boat>!'},
  {title:['rain','blue sky','BOAT BLUE','green']},
  {title:'"<em>Blue</em>" / a\'b & boat'},
  {title:'Blueberry blue-blue blue. Boat'},
  {title:'other',item:{name:'First Café'}},
];
const markup = '&quot;&lt;em&gt;<em>Blue</em>&lt;&#x2F;em&gt;&quot; &#x2F; a&#x27;b &amp; ';
const repeated = 'Blueberry <em>blue</em>-<em>blue</em> <em>blue</em>. ';
const trials = [
  ['title','blue',{
    0:['🚤 Café &amp; <em>BLUE</em> &lt;boat&gt;!'],
    1:['<em>blue</em> sky','BOAT <em>BLUE</em>'],
    2:[markup+'boat'],
    3:[repeated+'Boat']
  }],
  ['title','boat blue',{
    0:['🚤 Café &amp; <em>BLUE</em> &lt;<em>boat</em>&gt;!'],
    1:['<em>blue</em> sky','<em>BOAT</em> <em>BLUE</em>'],
    2:[markup+'<em>boat</em>'],
    3:[repeated+'<em>Boat</em>']
  }],
  ['title','café',{0:['🚤 <em>Café</em> &amp; BLUE &lt;boat&gt;!']}],
  ['item.name','café',{4:['First <em>Café</em>']}],
  ['title','absent',{}]
];

async function probe(port) {
  assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);
  const base = 'http://127.0.0.1:' + port + '/highlight-' + randomUUID();
  async function call(method,path,body,status=200) {
    const bulk = typeof body === 'string';
    const response = await fetch(base + path, {
      method, redirect:'error', signal:AbortSignal.timeout(15000),
      headers:{'content-type':bulk ? 'application/x-ndjson' : 'application/json'},
      body:bulk ? body : JSON.stringify(body)
    });
    const data = await response.json();
    assert.equal(response.status,status,method + ' ' + path + ' ' + JSON.stringify(data).slice(0,200));
    return data;
  }
  await call('PUT','',{mappings:{properties:{
    title:{type:'text'}, item:{properties:{name:{type:'text'}}}
  }}});
  try {
    const batch = docs.flatMap((source,i) => [{index:{_id:String(i)}},source]);
    const written = await call('POST','/_bulk?refresh=true',batch.map(x => JSON.stringify(x)).join('\n') + '\n');
    assert.equal(written.errors,false);
    for (const [field,text,expected] of trials) {
      const plain = await call('POST','/_search',{query:{match:{[field]:text}}});
      const result = await call('POST','/_search',{
        query:{match:{[field]:text}},
        highlight:{encoder:'html',number_of_fragments:0,fields:{[field]:{}}}
      });
      assert.equal(result.hits.total.value,Object.keys(expected).length);
      assert.deepEqual(result.hits.hits.map(({highlight,...row})=>row),plain.hits.hits);
      for (const hit of result.hits.hits) {
        assert.deepEqual(hit._source,docs[Number(hit._id)]);
        assert.deepEqual(hit.highlight,{[field]:expected[hit._id]});
      }
    }
    console.log(port, trials.length, 'whole-value HTML highlight cases passed');
  } finally {
    await call('DELETE','');
  }
}
assert.ok(process.argv.length >= 3, 'Usage: node benchmarks/highlight.mjs PORT [SECOND_PORT]');
for (const port of process.argv.slice(2)) await probe(port);
