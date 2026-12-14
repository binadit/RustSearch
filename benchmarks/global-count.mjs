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
  const baseline=await send('GET','/_count');
  assert.equal(baseline._shards.failed,0);
  const selected={query:{ids:{values:[suffix]}}};
  async function check(n) {
    const total=await send('GET','/_count');
    assert.equal(total.count,baseline.count+n);
    const filtered=await send('POST','/_count',selected);
    assert.equal(filtered.count,n);
    for(const result of [total,filtered]) {
      assert.equal(result._shards.total,baseline._shards.total+n);
      assert.equal(result._shards.successful,result._shards.total);
      assert.equal(result._shards.failed,0);
    }
  }
  await check(0);
  const cleanup=[];
  try {
    await send('PUT',index,{...settings,mappings:{properties:{label:{type:'keyword'}}}});
    cleanup.unshift(()=>send('DELETE',index));
    await send('PUT',index+'/_alias/current-'+suffix);
    cleanup.unshift(()=>send('DELETE',index+'/_alias/current-'+suffix));
    await send('PUT',index+'/_doc/'+suffix+'?refresh=true',{label:'blue'},201);
    await check(1);
    assert.equal((await send('GET',index+'/_count')).count,1);
    await send('PUT',template,{index_patterns:[name+'*'],data_stream:{},template:{...settings,mappings:{properties:{'@timestamp':{type:'date'}}}}});
    cleanup.unshift(()=>send('DELETE',template));
    await send('PUT',stream);
    cleanup.unshift(async()=>{
      const active=(await send('GET',stream)).data_streams[0].indices.at(-1);
      return send('DELETE',stream,undefined,200,reference?{}:{'if-match':JSON.stringify(active.index_uuid)});
    });
    await send('PUT',path+'/_create/'+suffix+'?refresh=true',{'@timestamp':'2026-01-02T03:04:05Z'},201);
    await check(2);
    const uuid=(await send('GET',stream)).data_streams[0].indices[0].index_uuid;
    const guard=reference?{}:{'if-match':JSON.stringify(uuid),'x-rustsearch-stream-rollover':'true'};
    await send('POST',path+'/_rollover',{},200,guard);
    await send('PUT',path+'/_create/'+suffix+'?refresh=true',{'@timestamp':'2026-01-03T03:04:05Z'},201);
    await check(3);
    assert.equal((await send('GET',path+'/_count')).count,2);
  } finally {
    const errors=[];
    for(const remove of cleanup) {
      try { await remove(); } catch(error) { errors.push(error); }
    }
    if(errors.length) throw new AggregateError(errors,'Failed to remove owned fixtures');
  }
  await check(0);
  console.log(port,'GET/POST global count, alias exclusion and both stream generations passed');
}
assert.ok(process.argv.length>2,'usage: node benchmarks/global-count.mjs PORT [SECOND_PORT]');
for(const port of process.argv.slice(2)) await run(port);
