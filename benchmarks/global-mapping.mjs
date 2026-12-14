// Disposable, idle loopback catalogs only. Only the generated index, alias, template and stream are modified.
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
  const suffix=randomUUID(), index='/stock-'+suffix, name='events-'+suffix;
  const stream='/_data_stream/'+name, template='/_index_template/'+name, path='/'+name;
  const settings=reference?{settings:{number_of_shards:1,number_of_replicas:0}}:{};
  const alias='/current-'+suffix;
  const ordinary={mappings:{properties:{label:{type:'keyword'}}}};
  const event={mappings:{properties:{'@timestamp':{type:'date'},rank:{type:'long'}}}};
  async function check(ordinaryPresent,generations) {
    const expected={};
    if(ordinaryPresent) expected[index.slice(1)]=ordinary;
    const backings={};
    if(generations) {
      const members=(await send('GET',stream)).data_streams[0].indices;
      assert.equal(members.length,generations);
      for(const row of members) backings[row.index_name]=reference?{mappings:{...event.mappings,_data_stream_timestamp:{enabled:true}}}:event;
    }
    for(const action of ['/_mapping','/_mappings']) {
      const all=await send('GET',action);
      const owned=Object.fromEntries(Object.entries(all).filter(([name])=>name.includes(suffix)));
      assert.deepEqual(owned,{...expected,...backings});
      if(ordinaryPresent){
        assert.deepEqual(await send('GET',index+action),expected);
        assert.deepEqual(await send('GET',alias+action),expected);
      }
      if(generations) assert.deepEqual(await send('GET',path+action),backings);
    }
  }
  await check(false,0);
  const cleanup=[];
  try {
    await send('PUT',index,{...settings,...ordinary});
    cleanup.unshift(()=>send('DELETE',index));
    await send('PUT',index+'/_alias'+alias);
    cleanup.unshift(()=>send('DELETE',index+'/_alias'+alias));
    await check(true,0);
    await send('PUT',template,{index_patterns:[name+'*'],data_stream:{},template:{...settings,...event}});
    cleanup.unshift(()=>send('DELETE',template));
    await send('PUT',stream);
    cleanup.unshift(async()=>{
      const active=(await send('GET',stream)).data_streams[0].indices.at(-1);
      return send('DELETE',stream,undefined,200,reference?{}:{'if-match':JSON.stringify(active.index_uuid)});
    });
    await check(true,1);
    const uuid=(await send('GET',stream)).data_streams[0].indices[0].index_uuid;
    const guard=reference?{}:{'if-match':JSON.stringify(uuid),'x-rustsearch-stream-rollover':'true'};
    await send('POST',path+'/_rollover',{},200,guard);
    await check(true,2);
  } finally {
    const errors=[];
    for(const remove of cleanup) {
      try { await remove(); } catch(error) { errors.push(error); }
    }
    if(errors.length) throw new AggregateError(errors,'Failed to remove owned fixtures');
  }
  await check(false,0);
  console.log(port,'GET global and scoped mappings, alias exclusion and both stream generations passed');
}
assert.ok(process.argv.length>2,'usage: node benchmarks/global-mapping.mjs PORT [SECOND_PORT]');
for(const port of process.argv.slice(2)) await run(port);
