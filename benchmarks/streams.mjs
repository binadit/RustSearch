// Use only disposable loopback servers. RustSearch quarantines deleted backing data.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {request} from 'node:http';

async function run(port) {
  assert.match(port,/^[1-9][0-9]{0,4}$/);
  assert.ok(+port<=65535);
  function call(method,path,body,status=200,headers={}) {
    return new Promise((resolve,reject)=>{
      const bulk=typeof body==='string';
      const text=bulk?body:body===undefined?'':JSON.stringify(body);
      const req=request({hostname:'127.0.0.1',port,path,method,signal:AbortSignal.timeout(30000),
        headers:{...headers,'content-type':bulk?'application/x-ndjson':'application/json','content-length':Buffer.byteLength(text)}},res=>{
        const chunks=[];
        res.on('data',x=>chunks.push(x)).on('error',reject).on('end',()=>{
          try {
            assert.equal(res.statusCode,status,method+' '+path+' returned '+res.statusCode);
            resolve(JSON.parse(Buffer.concat(chunks).toString()));
          } catch(e) { reject(e); }
        });
      });
      req.on('error',reject).end(text);
    });
  }
  const reference=(await call('GET','/')).version.distribution==='opensearch';
  const name='events-'+randomUUID(), stream='/_data_stream/'+name, template='/_index_template/'+name;
  const at='2026-03-19T13:45:00+01:00';
  const event=kind=>({'@timestamp':at,kind,rank:kind==='login'?2:1});
  async function stats(maximum) {
    for(const route of [stream+'/_stats','/_data_stream/_stats']) {
      const result=await call('GET',route);
      const own=result.data_streams.filter(row=>row.data_stream===name);
      assert.equal(own.length,1);
      const [row]=own;
      assert.equal(row.backing_indices,1);
      assert.equal(row.maximum_timestamp,maximum);
      assert.ok(Number.isSafeInteger(row.store_size_bytes) && row.store_size_bytes>=0);
      if(maximum>0) assert.ok(row.store_size_bytes>0);
      assert.equal(result.data_stream_count,result.data_streams.length);
      assert.equal(result.backing_indices,result.data_streams.reduce((sum,s)=>sum+s.backing_indices,0));
      assert.equal(result.total_store_size_bytes,result.data_streams.reduce((sum,s)=>sum+s.store_size_bytes,0));
      if(route===stream+'/_stats') {
        assert.equal(result.data_stream_count,1);
        assert.equal(result._shards.failed,0);
      }
    }
  }
  assert.equal((await call('GET',stream+'/_stats',undefined,404)).error.type,'index_not_found_exception');
  let created=false;
  await call('PUT',template,{index_patterns:[name+'*'],data_stream:{},template:{mappings:{properties:{'@timestamp':{type:'date'},kind:{type:'keyword'},rank:{type:'long'}}}}});
  try {
    assert.equal((await call('PUT',stream)).acknowledged,true);
    created=true;
    await stats(0);
    const info=(await call('GET',stream)).data_streams;
    assert.equal(info.length,1);
    const [meta]=info;
    assert.equal(meta.name,name);
    assert.equal(meta.generation,1);
    assert.equal(meta.timestamp_field.name,'@timestamp');
    assert.equal(meta.template,name);
    assert.equal(meta.indices.length,1);
    const backing=meta.indices[0].index_name;
    assert.ok(backing.startsWith('.ds-'+name+'-') && backing.endsWith('000001'));
    assert.ok(meta.indices[0].index_uuid);
    assert.ok((await call('GET','/_data_stream')).data_streams.some(row=>row.name===name));
    const path='/'+name;
    assert.equal((await call('POST',path+'/_doc?refresh=true',event('login'),201))._index,backing);
    assert.equal((await call('PUT',path+'/_create/two?refresh=true',event('logout'),201))._index,backing);
    await call('PUT',path+'/_create/two',event('login'),409);
    await call('PUT',path+'/_create/bad',{kind:'login'},400);
    await call('PUT',path+'/_doc/update',event('login'),400);
    const ndjson=[{create:{_id:'three'}},event('login'),{create:{_id:'four'}},{kind:'login'}].map(x=>JSON.stringify(x)).join('\n')+'\n';
    const batch=await call('POST',path+'/_bulk?refresh=true',ndjson);
    assert.equal(batch.errors,true);
    assert.deepEqual(batch.items.map(x=>x.create.status),[201,400]);
    const query={term:{kind:'login'}};
    assert.equal((await call('GET',path+'/_count')).count,3);
    assert.equal((await call('POST',path+'/_count',{query})).count,2);
    const page=await call('POST',path+'/_search',{sort:[{rank:'asc'},{_id:'asc'},{_index:'asc'}]});
    assert.equal(page.hits.total.value,3);
    assert.deepEqual(page.hits.hits[0].sort,[1,'two',backing]);
    assert.deepEqual(page.hits.hits.map(hit=>hit.sort[2]),[backing,backing,backing]);
    const hits=(await call('POST',path+'/_search',{query})).hits;
    assert.equal(hits.total.value,2);
    assert.equal(hits.hits.length,2);
    for(const hit of hits.hits) {
      assert.equal(hit._index,backing);
      assert.deepEqual(hit._source,event('login'));
    }
    assert.equal((await call('GET',path+'/_mapping'))[backing].mappings.properties['@timestamp'].type,'date');
    if(!reference) {
      assert.equal((await call('GET','/_stats/docs')).indices[backing].primaries.docs.count,3);
      assert.ok((await call('GET','/_cat/indices?format=json')).some(row=>row.index===backing && row['docs.count']==='3'));
    }
    await stats(Date.parse(at));
    await call('POST',path+'/_doc?refresh=true',{'@timestamp':'2020-01-01T00:00:00Z'},201);
    await stats(Date.parse(at));
    assert.equal((await call('DELETE',stream)).acknowledged,true);
    created=false;
    assert.equal((await call('DELETE',stream)).acknowledged,true);
    await call('GET',stream,undefined,404);
    assert.equal((await call('PUT',stream)).acknowledged,true);
    created=true;
    const replacement=(await call('GET',stream)).data_streams[0].indices[0];
    assert.notEqual(replacement.index_uuid,meta.indices[0].index_uuid);
    assert.equal((await call('GET',path+'/_count')).count,0);
    await call('PUT',path+'/_create/two?refresh=true',event('login'),201);
    assert.equal((await call('GET',path+'/_count')).count,1);
    const guard=reference?{}:{'if-match':JSON.stringify(replacement.index_uuid),'x-rustsearch-stream-rollover':'true'};
    const preview=await call('POST',path+'/_rollover?dry_run=true',{});
    assert.equal(preview.dry_run,true);
    const switched=await call('POST',path+'/_rollover',{},200,guard);
    assert.equal(switched.rolled_over,true);
    assert.equal(switched.old_index,replacement.index_name);
    if(!reference) await call('POST',path+'/_rollover',{},412,guard);
    const current=(await call('GET',stream)).data_streams[0];
    assert.equal(current.generation,2);
    assert.equal(current.indices[1].index_name,switched.new_index);
    const early='2023-02-01T00:00:00.001Z';
    const newer=await call('PUT',path+'/_create/two?refresh=true',{'@timestamp':early,kind:'logout'},201);
    assert.equal(newer._index,switched.new_index);
    assert.equal((await call('GET',path+'/_count')).count,2);
    assert.equal((await call('POST',path+'/_count',{query})).count,1);
    const merged=await call('POST',path+'/_search',{sort:[{'@timestamp':'asc'},{'_id':'asc'},{'_index':'asc'}]});
    assert.deepEqual(merged.hits.hits.map(h=>h.sort),[[Date.parse(early),'two',switched.new_index],[Date.parse(at),'two',switched.old_index]]);
    for (const [kind,index] of [['login',switched.old_index],['logout',switched.new_index],['LOGIN',null]]) {
      for(const field of ['rank','@timestamp']){
        const filtered=await call('POST',path+'/_search',{query:{term:{kind}},sort:[{[field]:'desc'},{'_id':'asc'},{'_index':'asc'}]});
        assert.deepEqual(filtered.hits.total,{value:index?1:0,relation:'eq'});
        assert.deepEqual(filtered.hits.hits.map(h=>h._index),index?[index]:[]);
      }
    }
    const totals=await call('GET',stream+'/_stats');
    assert.equal(totals.backing_indices,2);
    assert.equal(totals.data_streams[0].maximum_timestamp,Date.parse(at));
    console.log(port,'Stream deletion, recreation, stats, metadata, append, conflict, failed writes, mixed bulk, counts, search, mapping, rollover, exact keyword terms and timestamp sorting passed');
  } finally {
    if(created) {
      const active=(await call('GET',stream)).data_streams[0].indices.at(-1);
      await call('DELETE',stream,undefined,200,reference?{}:{'if-match':JSON.stringify(active.index_uuid)});
    }
    await call('DELETE',template);
  }
}
assert.ok(process.argv.length>2);
for(const port of process.argv.slice(2)) await run(port);
