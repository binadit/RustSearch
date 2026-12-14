// Use only disposable loopback servers. The local stream lives until the test directory is removed.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {request} from 'node:http';

async function run(port) {
  assert.match(port,/^[1-9][0-9]{0,4}$/);
  assert.ok(+port<=65535);
  function call(method,path,body,status=200) {
    return new Promise((resolve,reject)=>{
      const bulk=typeof body==='string';
      const text=bulk?body:body===undefined?'':JSON.stringify(body);
      const req=request({hostname:'127.0.0.1',port,path,method,signal:AbortSignal.timeout(30000),
        headers:{'content-type':bulk?'application/x-ndjson':'application/json','content-length':Buffer.byteLength(text)}},res=>{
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
  const event=kind=>({'@timestamp':at,kind});
  let created=false;
  await call('PUT',template,{index_patterns:[name+'*'],data_stream:{},template:{mappings:{properties:{'@timestamp':{type:'date'},kind:{type:'keyword'}}}}});
  try {
    assert.equal((await call('PUT',stream)).acknowledged,true);
    created=true;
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
    console.log(port,'Single-generation stream metadata, append, conflict, failed writes, mixed bulk, counts, search and mapping passed');
  } finally {
    if(reference && created) await call('DELETE',stream);
    if(reference || !created) await call('DELETE',template);
  }
}
assert.ok(process.argv.length>2);
for(const port of process.argv.slice(2)) await run(port);
