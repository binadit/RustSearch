// Fixed expectations, matching the same parent at most once per numeric bucket.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const docs = [
  {group:'a', cents:[-21,-20,-20,null,-11,0,9,30], reading:[-2.5,-1.25,1.25]},
  {group:'a', cents:[-11,10,31], reading:[-1.251,-1.25,-1.249,1.25]},
  {group:'a', cents:null, reading:[]},
  {group:'a'},
  {group:'b', cents:500, reading:50}
];
const cents = {field:'cents', interval:10};
const group = {term:{group:'a'}};
const all = [[-30,1],[-20,2],[-10,0],[0,1],[10,1],[20,0],[30,2]];
const trials = [
  [group,cents,all],
  [group,{...cents,min_doc_count:1},all.filter(([,n]) => n > 0)],
  [group,{...cents,min_doc_count:2},[[-20,2],[30,2]]],
  [group,{...cents,extended_bounds:{min:-31,max:41}},[[-40,0],...all,[40,0]]],
  [group,{...cents,extended_bounds:{min:-7,max:15}},all],
  [group,{field:'reading',interval:1.25},[[-2.5,2],[-1.25,2],[0,0],[1.25,2]]],
  [{term:{group:'none'}},cents,[]],
  [{term:{group:'none'}},{...cents,extended_bounds:{min:-1,max:10}},[[-10,0],[0,0],[10,0]]],
  [{ids:{values:['2','3']}},cents,[]],
  [{term:{group:'b'}},cents,[[500,1]]],
];

async function probe(port) {
  assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);
  const base = 'http://127.0.0.1:' + port + '/histogram-' + randomUUID();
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
    group:{type:'keyword'}, cents:{type:'long'}, reading:{type:'double'}
  }}});
  try {
    const batch = docs.flatMap((source,i) => [{index:{_id:String(i)}},source]);
    const written = await call('POST','/_bulk?refresh=true',batch.map(x => JSON.stringify(x)).join('\n') + '\n');
    assert.equal(written.errors,false);
    for (const [i,[query,histogram,expected]] of trials.entries()) {
      const typed = i % 2 === 1;
      const result = await call('POST','/_search?typed_keys=' + typed,{
        from:1, size:typed ? 1 : 0, query, aggs:{bands:{histogram}}
      });
      const name = typed ? 'histogram#bands' : 'bands';
      assert.deepEqual(result.aggregations,{[name]:{
        buckets:expected.map(([key,doc_count]) => ({key,doc_count}))
      }},'trial ' + i);
    }
    for (const interval of [0,-1]) {
      await call('POST','/_search',{aggs:{bands:{histogram:{...cents,interval}}}},400);
    }
    console.log(port, 'OK:', trials.length, 'numeric histograms and 2 invalid intervals');
  } finally {
    await call('DELETE','');
  }
}
assert.ok(process.argv.length >= 3, 'Usage: node benchmarks/histogram.mjs PORT [SECOND_PORT]');
for (const port of process.argv.slice(2)) await probe(port);
