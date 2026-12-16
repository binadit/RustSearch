// Disposable loopback targets only. Each run owns its index.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

async function run(port) {
  assert.match(port,/^[1-9][0-9]{0,4}$/);
  assert.ok(+port<=65535);
  async function send(method,path,body,status=200,extra={}) {
    const res=await fetch('http://127.0.0.1:'+port+path,{
      method,headers:{'content-type':'application/json',...extra},body:JSON.stringify(body),
      redirect:'error',signal:AbortSignal.timeout(30000)
    });
    const text=await res.text();
    assert.equal(res.status,status,method+' '+path+' returned '+res.status);
    return JSON.parse(text);
  }
  const reference=(await send('GET','/')).version.distribution==='opensearch';
  const index='/collapse-'+randomUUID();
  const settings=reference?{settings:{number_of_shards:1,number_of_replicas:0}}:{};
  const properties={brand:{type:'keyword'},rank:{type:'long'}};
  const create=await send('PUT',index,{...settings,mappings:{properties}});
  assert.equal(create.acknowledged,true);
  try{
    for (const [id,brand,rank] of [['a','x',[1,5,5]],['b','x',1],['c',null,2],['d',undefined,3],['e','',4],['f','é',undefined]]) {
      await send('PUT',index+'/_doc/'+id+'?refresh=true',{brand,rank},201);
    }
    const query=(order='asc',options={})=>send('POST',index+'/_search',{collapse:{field:'brand'},sort:[{rank:order},{_id:'asc'}],...options});
    const page=async(order,options,total,rows)=>{
      const {hits}=await query(order,options);
      assert.deepEqual(hits.total,{value:total,relation:'eq'});
      assert.deepEqual(hits.hits.map(h=>[h._id,h.sort,h.fields,h._score]),
        rows.map(([id,n,key])=>[id,[n,id],key===undefined?undefined:{brand:[key]},null]));
    };
    await page('asc',{query:{match_all:{}}},6,[['a',1,'x'],['c',2],['e',4,''],['f',2**63,'é']]);
    await page('desc',{},6,[['a',5,'x'],['e',4,''],['d',3],['f',-(2**63),'é']]);
    await page('desc',{from:1,size:2},6,[['e',4,''],['d',3]]);
    await page('asc',{from:4,size:2},6,[]);
    await page('asc',{query:{term:{brand:'x'}}},2,[['a',1,'x']]);
    for(const order of ['asc','desc']){
      const sort=[{rank:order},{_id:'asc'}];
      for(const size of [1,2]){
        const collapse={field:'brand',inner_hits:{name:'offers',size,sort,_source:false}};
        for(const [filter,groups] of [
          [{match_all:{}},order==='asc'?['ab','cd','e','f']:['ab','e','dc','f']],
          [{range:{rank:{gte:2}}},order==='asc'?['a','cd','e']:['a','e','dc']]
        ]){
          const {hits}=await query(order,{collapse,query:filter});
          assert.deepEqual(hits.hits.map(h=>h._id),groups.map(g=>g[0]));
          for(const [i,h] of hits.hits.entries()){
            const inner=h.inner_hits.offers.hits;
            assert.equal(inner.total.value,groups[i].length);
            assert.deepEqual(inner.hits.map(row=>row._id),[...groups[i]].slice(0,size));
            for(const row of inner.hits){
              assert.equal(row._source,undefined);
              assert.equal(row.sort[1],row._id);
              assert.equal(row._score,null);
            }
          }
        }
      }
    }
    console.log(port,'8 collapse inner hit cases verified');
    await send('PUT',index+'/_doc/m?refresh=true',{brand:['x','y'],rank:7},201);
    await send('POST',index+'/_search',{collapse:{field:'brand'},sort:[{rank:'asc'},{_id:'asc'}]},reference?500:400);
    console.log(port, 'collapse OK: numeric arrays, ties, missing, pages, total, filter, multivalue rejection');
  }finally{await send('DELETE',index)}
}
assert.ok(process.argv.length>2,'usage: node benchmarks/collapse.mjs PORT [SECOND_PORT]');
for(const port of process.argv.slice(2)) await run(port);
