// Disposable loopback fixtures. Do not log unrelated pipeline definitions.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {request} from 'node:http';

async function probe(port) {
  assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);
  const name = 'ingest-' + randomUUID();
  const base = '/_ingest/pipeline';
  const path = base + '/' + name;
  const index = '/' + name;
  const pipeline = {processors:[
    {trim:{field:'name'}}, {lowercase:{field:'name'}},
    {rename:{field:'name',target_field:'label'}},
    {uppercase:{field:'sku'}}, {set:{field:'kind',value:'part'}},
    {remove:{field:'temp',ignore_missing:true}}
  ]};
  const source = {name:' CAFÉ ',sku:'ab-04',temp:99};
  const expected = {label:'café',sku:'AB-04',kind:'part'};
  function call(method, path, body, status=200) {
    return new Promise((resolve,reject)=>{
      const data = typeof body==='string' ? body : body ? JSON.stringify(body) : '';
      const req = request({hostname:'127.0.0.1',port,method,path,signal:AbortSignal.timeout(30000),
        headers:{'content-type':'application/json','content-length':Buffer.byteLength(data)}},res=>{
        const chunks=[];
        res.on('data',c=>chunks.push(c)).on('error',reject).on('end',()=>{
          try {
            assert.equal(res.statusCode,status,method+' '+path+' returned '+res.statusCode);
            resolve(JSON.parse(Buffer.concat(chunks).toString()));
          } catch(e) { reject(e); }
        });
      });
      req.on('error',reject).end(data);
    });
  }
  const at = '2026-03-19T13:45:00+01:00';
  const split = {split:{field:'tags',separator:',',target_field:'parts'}};
  const join = {join:{field:'parts',separator:' / ',target_field:'title'}};
  const tags = ['red,,café,',',blue','',',,',' a ',null,42];
  const preview=await call('POST',base+'/_simulate',{pipeline:{processors:[split,join]},docs:tags.map(tags=>({_source:{tags}}))});
  const arrays=[['red','','café'],['','blue'],[''],[],[' a ']];
  assert.equal(preview.docs.length,tags.length);
  for(const [i,parts] of arrays.entries()){
    assert.deepEqual(preview.docs[i].doc._source,{tags:tags[i],parts,title:parts.join(' / ')});
  }
  for(const row of preview.docs.slice(arrays.length)) assert.ok(row.error);
  const stamped = await call('POST',base+'/_simulate',{
    pipeline:{processors:[{rename:{field:'observed',target_field:'@timestamp'}},{trim:{field:'@timestamp'}}]},
    docs:[{_source:{observed:' '+at+' '}},{_source:{observed:at,'@timestamp':at}}]
  });
  assert.deepEqual(stamped.docs[0].doc._source,{'@timestamp':at});
  assert.ok(stamped.docs[1].error);
  const convert = {processors:[
    {convert:{field:'raw',type:'integer',target_field:'qty'}},
    {convert:{field:'large',type:'long'}},
    {convert:{field:'enabled',type:'boolean'}},
    {convert:{field:'key',type:'string',ignore_missing:true}}
  ]};
  const valid = {raw:['+0042','-2147483648'],qty:0,large:'2147483648',enabled:'TrUe',key:123};
  const result = {...valid,qty:[42,-2147483648],large:2147483648,enabled:true,key:'123'};
  const rejected = [
    {raw:['2','2147483648']}, {raw:' 21'}, {large:'9223372036854775808'},
    {large:1.75}, {enabled:'yes'}, {enabled:1}, {key:['ok',null]}
  ].map(patch => ({...valid,...patch}));
  let created=false;
  await call('PUT',path,pipeline);
  try {
    for (const endpoint of [base,path]) assert.deepEqual((await call('GET',endpoint))[name],pipeline);
    for (const method of ['GET','POST']) {
      const docs=[{_source:source},{_source:{}}];
      for(const [endpoint,body] of [[base,{pipeline,docs}],[path,{docs}]]) {
        const result=await call(method,endpoint+'/_simulate',body);
        assert.deepEqual(result.docs[0].doc._source,expected);
        assert.equal(result.docs[1].error.type,'illegal_argument_exception');
      }
    }
    await call('PUT',index,{mappings:{properties:{
      label:{type:'keyword'},sku:{type:'keyword'},kind:{type:'keyword'},
      raw:{type:'keyword'},qty:{type:'long'},large:{type:'long'},enabled:{type:'boolean'},key:{type:'keyword'}
    }}});
    created=true;
    const url=index+'/_doc/a?pipeline='+name+'&refresh=true';
    await call('PUT',url,source,201);
    await call('PUT',url,{},400);
    assert.deepEqual((await call('GET',index+'/_doc/a'))._source,expected);
    const bulk=index+'/_bulk?pipeline='+name+'&refresh=true';
    const rows=[{index:{_id:'b'}},source,{index:{_id:'a'}},{},
                {create:{_id:'c'}},source,{delete:{_id:'missing'}}];
    const batch=await call('POST',bulk,rows.map(v=>JSON.stringify(v)).join('\n')+'\n');
    assert.equal(batch.errors,true);
    assert.deepEqual(batch.items.map(x=>Object.values(x)[0].status),[201,400,201,404]);
    assert.ok(batch.items[1].index.error);
    for(const id of ['a','b','c'])
      assert.deepEqual((await call('GET',index+'/_doc/'+id))._source,expected);
    await call('PUT',path,convert);
    const preview=await call('POST',path+'/_simulate',{
      docs:[valid,...rejected].map(_source=>({_source}))
    });
    assert.deepEqual(preview.docs[0].doc._source,result);
    for(const row of preview.docs.slice(1)) assert.ok(row.error);
    await call('PUT',url,valid);
    await call('PUT',url,rejected[0],400);
    const mixed=await call('POST',bulk,[
      {index:{_id:'a'}},rejected[2],{create:{_id:'d'}},valid
    ].map(row=>JSON.stringify(row)).join('\n')+'\n');
    assert.equal(mixed.errors,true);
    assert.deepEqual(mixed.items.map(x=>Object.values(x)[0].status),[400,201]);
    for (const id of ['a','d'])
      assert.deepEqual((await call('GET',index+'/_doc/'+id))._source,result);
  } finally {
    try { if(created) await call('DELETE',index); }
    finally { await call('DELETE',path); }
  }
  await call('GET',path,undefined,404);
  console.log(port,'Ingest CRUD, inline and named simulations, stored source, mixed bulk, timestamp rename, split, join, convert and failed replacement passed');
}
assert.ok(process.argv.length>2);
for(const port of process.argv.slice(2)) await probe(port);
