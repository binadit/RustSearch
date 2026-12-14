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
  function inspect(row,n) {
    const [replica]=row.shards['0'];
    const visible=Object.entries(replica.segments).filter(([,s])=>s.search);
    assert.equal(replica.num_search_segments,visible.length);
    let docs=0;
    for(const [id,s] of visible) {
      assert.ok(id.length>0);
      if(!reference) assert.match(id,/^[a-f0-9]{32}$/);
      assert.ok(Number.isInteger(s.num_docs)&&s.num_docs>=0);
      assert.ok(Number.isInteger(s.deleted_docs)&&s.deleted_docs>=0);
      assert.ok(Number.isInteger(s.size_in_bytes)&&s.size_in_bytes>0);
      docs+=s.num_docs;
    }
    assert.equal(docs,n);
  }
  async function check(docs,generations) {
    const expected={};
    if(docs!==null) expected[index.slice(1)]=docs;
    const backings={};
    if(generations) {
      const members=(await send('GET',stream)).data_streams[0].indices;
      assert.equal(members.length,generations);
      for(const row of members) backings[row.index_name]=1;
    }
    async function read(target,rows) {
      const result=await send('GET',target+'/_segments');
      assert.equal(result._shards.failed,0);
      assert.equal(result._shards.successful,result._shards.total);
      if(target) assert.equal(result._shards.total,Object.keys(rows).length);
      const keys=Object.keys(result.indices).filter(k=>target||k.includes(suffix));
      assert.deepEqual(keys.sort(),Object.keys(rows).sort());
      for(const [key,n] of Object.entries(rows)) inspect(result.indices[key],n);
    }
    await read('',{...expected,...backings});
    if(docs!==null) {
      await read(index,expected);
      await read(alias,expected);
    }
    if(generations) await read(path,backings);
  }
  await check(null,0);
  const cleanup=[];
  try {
    await send('PUT',index,{...settings,...ordinary});
    cleanup.unshift(()=>send('DELETE',index));
    await send('PUT',index+'/_alias'+alias);
    cleanup.unshift(()=>send('DELETE',index+'/_alias'+alias));
    await check(0,0);
    await send('PUT',index+'/_doc/a?refresh=true',{label:'blue'},201);
    await send('PUT',index+'/_doc/b?refresh=true',{label:'green'},201);
    await send('PUT',index+'/_doc/a?refresh=true',{label:'red'});
    await check(2,0);
    await send('DELETE',index+'/_doc/b?refresh=true');
    await check(1,0);
    await send('PUT',template,{index_patterns:[name+'*'],data_stream:{},template:{...settings,...event}});
    cleanup.unshift(()=>send('DELETE',template));
    await send('PUT',stream);
    cleanup.unshift(async()=>{
      const active=(await send('GET',stream)).data_streams[0].indices.at(-1);
      return send('DELETE',stream,undefined,200,reference?{}:{'if-match':JSON.stringify(active.index_uuid)});
    });
    await send('PUT',path+'/_create/a?refresh=true',{'@timestamp':'2026-01-02T03:04:05Z',rank:1},201);
    await check(1,1);
    const uuid=(await send('GET',stream)).data_streams[0].indices[0].index_uuid;
    const guard=reference?{}:{'if-match':JSON.stringify(uuid),'x-rustsearch-stream-rollover':'true'};
    await send('POST',path+'/_rollover',{},200,guard);
    await send('PUT',path+'/_create/b?refresh=true',{'@timestamp':'2026-02-02T03:04:05Z',rank:2},201);
    await check(1,2);
  } finally {
    const errors=[];
    for(const remove of cleanup) {
      try { await remove(); } catch(error) { errors.push(error); }
    }
    if(errors.length) throw new AggregateError(errors,'Failed to remove owned fixtures');
  }
  await check(null,0);
  console.log(port,'GET global and named searchable segments, alias, replacement, delete and stream generations passed');
}
assert.ok(process.argv.length>2,'usage: node benchmarks/segments.mjs PORT [SECOND_PORT]');
for(const port of process.argv.slice(2)) await run(port);
