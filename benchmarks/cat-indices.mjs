// Disposable loopback targets only. Inspect only the resources created by this run.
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
  const base='cat-'+randomUUID(), index=base+'-index', alias=base+'-alias', name=base+'-events';
  const stream='/_data_stream/'+name, template='/_index_template/'+name;
  const settings=reference?{settings:{number_of_shards:1,number_of_replicas:0}}:{};
  const cat='/_cat/indices';
  const columns='?format=json&h=health,status,index,docs.count,h,s,i,idx,dc,docsCount';
  const cleanup=[];
  async function check(target,expected) {
    const rows=await send('GET',cat+target+columns);
    const mine=target?rows:rows.filter(r=>r.index.includes(base));
    mine.sort((a,b)=>a.index.localeCompare(b.index));
    assert.deepEqual(mine,expected.map(([index,count])=>({
      health:'green',status:'open',index,'docs.count':count,h:'green',s:'open',i:index,idx:index,dc:count,docsCount:count
    })));
  }
  try {
    assert.equal((await send('GET',cat+'/'+index+columns,undefined,404)).error.type,'index_not_found_exception');
    await send('PUT','/'+index,{...settings,mappings:{properties:{label:{type:'keyword'}}}});
    cleanup.unshift(()=>send('DELETE','/'+index));
    const aliasPath='/'+index+'/_alias/'+alias;
    await send('PUT',aliasPath);
    cleanup.unshift(()=>send('DELETE',aliasPath));
    await send('PUT','/'+index+'/_doc/a?refresh=true',{label:'blue'},201);
    await check('/'+index,[[index,'1']]);
    await check('/'+alias,[[index,'1']]);
    await send('PUT',template,{index_patterns:[name+'*'],data_stream:{},template:{...settings,mappings:{properties:{'@timestamp':{type:'date'}}}}});
    cleanup.unshift(()=>send('DELETE',template));
    await send('PUT',stream);
    const active=async()=>(await send('GET',stream)).data_streams[0].indices.at(-1);
    cleanup.unshift(async()=>send('DELETE',stream,undefined,200,reference?{}:{'if-match':JSON.stringify((await active()).index_uuid)}));
    const append=id=>send('PUT','/'+name+'/_create/'+id+'?refresh=true',{'@timestamp':'2026-01-02T03:04:05Z'},201);
    await append('a');
    const old=await active();
    const guard=reference?{}:{'if-match':JSON.stringify(old.index_uuid),'x-rustsearch-stream-rollover':'true'};
    await send('POST','/'+name+'/_rollover',{},200,guard);
    await append('a');
    await append('b');
    const fresh=await active();
    const expected=[[old.index_name,'1'],[fresh.index_name,'2']];
    await check('/'+name,expected);
    await check('',[...expected,[index,'1']]);
  } finally {
    const errors=[];
    for(const remove of cleanup) {
      try { await remove(); } catch(error) { errors.push(error); }
    }
    if(errors.length) throw new AggregateError(errors,'Failed to remove owned fixtures');
  }
  console.log(port,'CAT indices, aliases, column spellings and stream generations passed');
}
assert.ok(process.argv.length>2,'usage: node benchmarks/cat-indices.mjs PORT [SECOND_PORT]');
for(const port of process.argv.slice(2)) await run(port);
