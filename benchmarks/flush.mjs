// Disposable, idle loopback catalogs only. A global flush touches every local reader.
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
  const baseline=(await send('GET','/_flush'))._shards;
  assert.equal(baseline.failed,0);
  async function flush(n,target='') {
    for(const method of ['GET','POST']) {
      const result=await send(method,target+'/_flush');
      assert.deepEqual(result._shards,{total:(target?0:baseline.total)+n,successful:(target?0:baseline.successful)+n,failed:0});
    }
  }
  const cleanup=[];
  try {
    await send('PUT',index,{...settings,mappings:{properties:{label:{type:'keyword'}}}});
    cleanup.unshift(()=>send('DELETE',index));
    await send('PUT',index+'/_alias/current-'+suffix);
    cleanup.unshift(()=>send('DELETE',index+'/_alias/current-'+suffix));
    await send('PUT',index+'/_doc/a?refresh=true',{label:'blue'},201);
    const before=await send('GET',index+'/_doc/a');
    await flush(1,index);
    await flush(1);
    assert.deepEqual(await send('GET',index+'/_doc/a'),before);
    assert.equal((await send('GET',index+'/_count')).count,1);
    await send('PUT',template,{index_patterns:[name+'*'],data_stream:{},template:{...settings,mappings:{properties:{'@timestamp':{type:'date'}}}}});
    cleanup.unshift(()=>send('DELETE',template));
    await send('PUT',stream);
    cleanup.unshift(async()=>{
      const active=(await send('GET',stream)).data_streams[0].indices.at(-1);
      return send('DELETE',stream,undefined,200,reference?{}:{'if-match':JSON.stringify(active.index_uuid)});
    });
    await send('PUT',path+'/_create/a?refresh=true',{'@timestamp':'2026-01-02T03:04:05Z'},201);
    await flush(2);
    const uuid=(await send('GET',stream)).data_streams[0].indices[0].index_uuid;
    const guard=reference?{}:{'if-match':JSON.stringify(uuid),'x-rustsearch-stream-rollover':'true'};
    await send('POST',path+'/_rollover',{},200,guard);
    await send('PUT',path+'/_create/b?refresh=true',{'@timestamp':'2026-01-03T03:04:05Z'},201);
    await flush(2,path);
    await flush(3);
    assert.equal((await send('GET',path+'/_count')).count,2);
  } finally {
    const errors=[];
    for(const remove of cleanup) {
      try { await remove(); } catch(error) { errors.push(error); }
    }
    if(errors.length) throw new AggregateError(errors,'Failed to remove owned fixtures');
  }
  await flush(0);
  console.log(port,'GET/POST global, physical and stream flush, unchanged revisions and alias exclusion passed');
}
assert.ok(process.argv.length>2,'usage: node benchmarks/flush.mjs PORT [SECOND_PORT]');
for(const port of process.argv.slice(2)) await run(port);
