// Disposable loopback targets only. Scroll IDs never go into URLs or output.
import {request} from 'node:http';
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

async function run(port) {
  assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port)<=65535);
  const index='/scroll-'+randomUUID();
  const next='/_search/scroll';
  const send=(method,path,body)=>new Promise((resolve,reject)=>{
    const payload=body?JSON.stringify(body):'';
    const req=request({hostname:'127.0.0.1',port,method,path,signal:AbortSignal.timeout(15000),
      headers:{'content-type':'application/json','content-length':Buffer.byteLength(payload)}},res=>{
      const chunks=[];
      res.on('data',chunk=>chunks.push(chunk)).on('error',reject).on('end',()=>{
        try {
          assert.ok(res.statusCode>=200 && res.statusCode<300,method+' '+path+' returned '+res.statusCode);
          resolve(JSON.parse(Buffer.concat(chunks).toString()));
        }catch(error){reject(error)}
      });
    });
    req.on('error',reject).end(payload);
  });
  const reference=(await send('GET','/')).version.distribution==='opensearch';
  const settings=reference?{settings:{number_of_shards:1,number_of_replicas:0}}:{};
  const created=await send('PUT',index,{...settings,mappings:{properties:{n:{type:'long'}}}});
  assert.equal(created.acknowledged,true);
  let id;
  try {
    const put=(key,n)=>send('PUT',index+'/_doc/'+key+'?refresh=true',{n});
    for(const [key,n] of [['c',2],['a',1],['b',1],['d',[3,-1]],['e',null]])await put(key,n);
    let response=await send('POST',index+'/_search?scroll=60s',{
      query:{match_all:{}},size:2,sort:[{n:'asc'},{_id:'asc'}]
    });
    for(const [page,expected] of [['d','a'],['b','c'],['e'],[]].entries()){
      if(page)response=await send(page===2?'GET':'POST',next,{scroll_id:id,scroll:'60s'});
      id=response._scroll_id;
      assert.ok(typeof id==='string' && id.length>0);
      assert.deepEqual(response.hits.total,{value:5,relation:'eq'});
      assert.deepEqual(response.hits.hits.map(h=>h._id),expected);
      if(!page){
        await put('b',99);
        await send('DELETE',index+'/_doc/c?refresh=true');
        await put('f',0);
      }else if(page===1)assert.equal(response.hits.hits[0]._source.n,1);
    }
    const result=await send('DELETE',next,{scroll_id:[id]});
    id=undefined;
    assert.equal(result.succeeded,true);
    // The older form names the cursor in the path. Only for this disposable data.
    response=await send('POST',index+'/_search?scroll=60s',{query:{match_all:{}},size:2,sort:[{n:'asc'},{_id:'asc'}]});
    const seen=response.hits.hits.map(h=>h._id);
    for(const method of ['GET','POST']){
      response=await send(method,next+'/'+response._scroll_id,{scroll:'60s'});
      seen.push(...response.hits.hits.map(h=>h._id));
    }
    assert.deepEqual(seen,['d','f','a','b','e']);
    assert.equal((await send('DELETE',next+'/'+response._scroll_id)).succeeded,true);
    console.log(port,'scroll OK: frozen hits across 3 writes, GET, POST, empty page and clear, freed',result.num_freed);
  } finally {
    try{if(id)await send('DELETE',next,{scroll_id:[id]})}
    finally{await send('DELETE',index)}
  }
}
assert.ok(process.argv.length>2,'usage: node benchmarks/scroll.mjs PORT [SECOND_PORT]');
for(const port of process.argv.slice(2))await run(port);
