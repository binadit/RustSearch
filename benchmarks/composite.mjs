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
  const index='/composite-'+randomUUID();
  const settings=reference?{settings:{number_of_shards:1,number_of_replicas:0}}:{};
  const source={tag:{terms:{field:'sku',order:'asc'}}};
  const properties={sku:{type:'keyword'},group:{type:'keyword'}};
  const docs=[
    {sku:['é','x','x','b','a','b',null],group:'a'},
    {sku:['b','a','A',''],group:'a'},
    {sku:null,group:'a'},
    {group:'a'},
    {sku:'excluded',group:'other'},
    {sku:'prior',group:'a'},
    {sku:'deleted',group:'a'},
  ];
  const expected=[['',1],['A',1],['a',2],['b',2],['x',1],['é',2]]
    .map(([tag,doc_count])=>({key:{tag},doc_count}));
  const request=async(size,after,typed=true)=>{
    const composite={sources:[source],size,after};
    const body={query:{term:{group:'a'}},size:1,from:1,aggs:{brands:{composite}}};
    const result=await send('POST',index+'/_search'+(typed?'?typed_keys=true':''),body);
    assert.equal(result.hits.total.value,5);
    assert.equal(result.hits.hits.length,1);
    return result.aggregations[typed?'composite#brands':'brands'];
  };
  await send('PUT',index,{...settings,mappings:{properties}});
  try {
    for(const [id,doc] of docs.entries()) await send('PUT',index+'/_doc/'+id+'?refresh=true',doc,201);
    await send('PUT',index+'/_doc/5?refresh=true',{sku:'é',group:'a'});
    await send('DELETE',index+'/_doc/6?refresh=true');
    for(const size of [1,2,4,10]) {
      let after;
      for(let pos=0;pos<expected.length;pos+=size) {
        const page=await request(size,after);
        const buckets=expected.slice(pos,pos+size);
        assert.deepEqual(page,{buckets,after_key:buckets.at(-1).key});
        after=page.after_key;
      }
      assert.deepEqual(await request(size,after),{buckets:[]});
    }
    assert.deepEqual(await request(2,{tag:'aa'},false),{buckets:expected.slice(3,5),after_key:{tag:'x'}});
    assert.deepEqual(await request(undefined,undefined,false),{buckets:expected,after_key:{tag:'é'}});
  } finally {
    await send('DELETE',index);
  }
  console.log(port,'Composite keyword pagination, duplicate values, filtered updates and deletes passed');
}
assert.ok(process.argv.length>2,'usage: node benchmarks/composite.mjs PORT [SECOND_PORT]');
for(const port of process.argv.slice(2)) await run(port);
