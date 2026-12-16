// Isolate field weights with symmetric term frequencies and one matching field per document.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const docs = [
  {title:'harbor',body:'boat',code:'dock',alias:'boat',live:true},
  {title:'boat',body:'harbor',code:'boat',alias:'dock',live:false},
  {title:'wharf',body:'wharf',code:'port',alias:'port',live:true}
];
const cases = [
  [1,1],[3,1],[1,2],[0.5,1],[1,0.25],[0.001,100],[100,0.001]
];
async function probe(port) {
  assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);
  const base = 'http://127.0.0.1:' + port + '/field-boost-' + randomUUID();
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
    title:{type:'text'},body:{type:'text'},code:{type:'keyword'},alias:{type:'keyword'},live:{type:'boolean'}
  }}});
  try {
    const batch = docs.flatMap((source,i) => [{index:{_id:String(i)}},source]);
    const written = await call('POST','/_bulk?refresh=true',batch.map(x => JSON.stringify(x)).join('\n') + '\n');
    assert.equal(written.errors,false);
    const query=fields=>({multi_match:{query:'boat',fields}});
    async function search(q){
      const result=await call('POST','/_search',{query:q});
      const counted=await call('POST','/_count',{query:q});
      assert.equal(counted.count,result.hits.total.value);
      return result.hits.hits;
    }
    for (const [first,second] of [['title','body'],['code','alias']]){
      const raw=await search(query([first,second]));
      const initial=Object.fromEntries(raw.map(hit=>[hit._id,hit._score]));
      assert.deepEqual(Object.keys(initial),['0','1']);
      for(const [a,b] of cases){
        const boosted=query([first+'^'+a,second+'^'+b]);
        const hits=await search(boosted);
        if(a===b) assert.deepEqual(hits,raw);
        else assert.deepEqual(hits.map(hit=>hit._id),a>b?['1','0']:['0','1']);
        for(const hit of hits){
          const expected=initial[hit._id]*(hit._id==='1'?a:b);
          assert.ok(Math.abs(hit._score/expected-1)<1e-5,JSON.stringify({a,b,hit,expected}));
        }
      }
      const weighted=query([first+'^3',second]);
      const filtered=await search({bool:{must:weighted,filter:{term:{live:true}}}});
      assert.deepEqual(filtered.map(hit=>hit._id),['0']);
      const explained=await call('POST','/_explain/1',{query:weighted});
      assert.equal(explained.matched,true);
      assert.ok(Math.abs(explained.explanation.value/initial['1']-3)<1e-5);
    }
    const score=(term,weight)=>({function_score:{query:{term},weight,boost_mode:'replace'}});
    const rank={bool:{should:[score({live:true},2),score({alias:'boat'},5),score({code:'boat'},3)]}};
    const scores=async q=>(await search(q)).map(hit=>[hit._id,hit._score]);
    assert.deepEqual(await scores(rank),[['0',7],['1',3],['2',2]]);
    assert.deepEqual(await scores({...rank,bool:{...rank.bool,filter:{term:{live:true}}}}),[['0',7],['2',2]]);
    assert.deepEqual(await scores(score({code:'boat'},0.5)),[['1',0.5]]);
    assert.deepEqual(await scores(score({code:'absent'},10)),[]);
    const details=await call('POST','/_explain/0',{query:rank});
    assert.equal(details.explanation.value,7);
    console.log(port,'4 function score comparisons and explanation passed');
    console.log(port, 2*cases.length,'field-weight comparisons plus filter and explanation checks passed');
  } finally {
    await call('DELETE','');
  }
}
assert.ok(process.argv.length >= 3, 'Usage: node benchmarks/field-boost.mjs PORT [SECOND_PORT]');
for (const port of process.argv.slice(2)) await probe(port);
