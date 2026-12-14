// Fixed expectations for a single-shard reference and a local RustSearch node.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports=process.argv.slice(2);
assert.ok(ports.length>0,'Usage: node benchmarks/nested-aggregation.mjs PORT [SECOND_PORT]');
for(const port of ports) {
  assert.match(port,/^[1-9]\d{0,4}$/);
  assert.ok(+port<=65535);
  await probe(port);
}

async function probe(port) {
  const name='nested-agg-'+randomUUID();
  async function send(method,path,body,status=200) {
    const response=await fetch('http://127.0.0.1:'+port+'/'+name+path,{
      method,redirect:'error',signal:AbortSignal.timeout(15000),
      headers:{'content-type':'application/json'},body:JSON.stringify(body)});
    assert.equal(response.status,status,method+' '+path+' returned '+response.status);
    return response.json();
  }
  const mappings={properties:{market:{type:'keyword'},offers:{type:'nested',properties:{
    tags:{type:'keyword'},price:{type:'long'}}}}};
  await send('PUT','',{mappings});
  try {
    let checks=0;
    async function check(query,parents,children,labels,size=10,other=0,typed=false) {
      const field='offers.tags';
      const agg={nested:{path:'offers'}};
      const expected={doc_count:children};
      if(labels) {
        agg.aggs={labels:{terms:{field,size}}};
        expected[typed?'sterms#labels':'labels']={
          doc_count_error_upper_bound:0,sum_other_doc_count:other,
          buckets:labels.map(([key,doc_count])=>({key,doc_count}))};
      }
      const result=await send('POST','/_search'+(typed?'?typed_keys=true':''),{
        size:1,query,aggs:{items:agg}});
      assert.equal(result.hits.total.value,parents);
      assert.equal(result._shards.failed,0);
      assert.deepEqual(result.aggregations,{[typed?'nested#items':'items']:expected});
      checks++;
    }
    const all={match_all:{}};
    await check(all,0,0,[]);
    const rows={
      a:{market:'retail',offers:[{tags:['blue','blue',null,'red']},{tags:'blue'},{price:30},{}]},
      b:{market:'retail',offers:{tags:'green'}},
      c:{market:'trade',offers:[{tags:['green','red']},{tags:null},{tags:[]}]},
      d:{market:'trade',offers:null},e:{market:'retail',offers:[]},f:{market:'retail'}
    };
    for(const [id,row] of Object.entries(rows)) await send('PUT','/_doc/'+id,row,201);
    await send('POST','/_refresh');
    const counts=[['blue',2],['green',2],['red',2]];
    await check(all,6,8);
    await check(all,6,8,counts);
    await check(all,6,8,counts.slice(0,2),2,2,true);
    await check({term:{market:'retail'}},4,5,[['blue',2],['green',1],['red',1]]);
    await check({nested:{path:'offers',score_mode:'none',query:{term:{'offers.tags':'blue'}}}},
      1,4,[['blue',2],['red',1]]);
    await check({term:{market:'unknown'}},0,0,[]);
    await send('DELETE','/_doc/c');
    await send('PUT','/_doc/a',{market:'trade',offers:[{tags:'red'},{tags:'red'}]});
    await send('POST','/_refresh');
    await check(all,5,3,[['red',2],['green',1]]);
    console.log(port+': '+checks+' nested aggregation checks passed');
  } finally {
    await send('DELETE','');
  }
}
