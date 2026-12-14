// Fixed expectations for one exact keyword filter bucket and numeric children.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const docs = [
  {group:['A','A','B'],price:[2,2,8],rating:[0.5,2.5],live:true},
  {group:'A',price:150,rating:5.5,live:false},
  {group:'a',price:100,live:true},
  {group:'A',price:null,live:true},
  {group:'A',price:-4,live:true},
  {live:true}
];
const live={term:{live:true}};
const empty={term:{group:'absent'}};
const metrics={sum:{sum:{field:'price'}},low:{min:{field:'price'}},high:{max:{field:'price'}},
  average:{avg:{field:'price'}},count:{value_count:{field:'price'}},ratings:{stats:{field:'rating'}}};
const zero=[0,null,null,null,0,{count:0,sum:0,min:null,max:null,avg:null}];
const trials=[
  [live,'A',3,[8,-4,8,2,4,{count:2,sum:3,min:0.5,max:2.5,avg:1.5}]],
  [live,'B',1,[12,2,8,4,3,{count:2,sum:3,min:0.5,max:2.5,avg:1.5}]],
  [live,'a',1,[100,100,100,100,1,zero.at(-1)]],
  [live,'absent',0,zero],
  [empty,'A',0,zero],
  [{ids:{values:['3']}},'A',1,zero],
  [{match_all:{}},'A',4,[158,-4,150,31.6,5,{count:3,sum:8.5,min:0.5,max:5.5,avg:8.5/3}]]
];
async function probe(port) {
  assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);
  const base = 'http://127.0.0.1:' + port + '/filter-' + randomUUID();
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
    group:{type:'keyword'},price:{type:'long'},rating:{type:'double'},live:{type:'boolean'}
  }}});
  try {
    const batch = docs.flatMap((source,i) => [{index:{_id:String(i)}},source]);
    const written = await call('POST','/_bulk?refresh=true',batch.map(x => JSON.stringify(x)).join('\n') + '\n');
    assert.equal(written.errors,false);
    for(const typed of [false,true]){
      for(const [query,group,count,expected] of trials){
        const filter={term:{group}};
        const definition={filter,[typed?'aggregations':'aggs']:metrics};
        const name=(type,key)=>typed?type+'#'+key:key;
        const response=await call('POST','/_search?typed_keys='+typed,{
          query,from:1,size:typed?1:0,aggs:{selected:definition,only:{filter}}
        });
        const bucket={doc_count:count};
        Object.entries(metrics).forEach(([key,spec],i)=>{
          const type=Object.keys(spec)[0];
          bucket[name(type,key)]=type==='stats'?expected[i]:{value:expected[i]};
        });
        assert.deepEqual(response.aggregations,{
          [name('filter','selected')]:bucket,[name('filter','only')]:{doc_count:count}
        });
      }
    }
    console.log(port, 2*trials.length,'keyword-filtered document counts and six numeric children passed');
  } finally {
    await call('DELETE','');
  }
}
assert.ok(process.argv.length >= 3, 'Usage: node benchmarks/filter-aggregation.mjs PORT [SECOND_PORT]');
for (const port of process.argv.slice(2)) await probe(port);
