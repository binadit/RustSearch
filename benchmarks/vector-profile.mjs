// Disposable loopback fixture. The two coordinate systems deliberately have the same dimension.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {vectorProfile} from '../tools/vector-profile.mjs';

const port=process.argv[2];
assert.ok(process.argv.length===3 && /^[1-9][0-9]{0,4}$/.test(port) && +port<=65535);
const owned=[];
const id=randomUUID();
const alias='active-'+id;
async function call(method,path,body,status=200){
  const res=await fetch('http://127.0.0.1:'+port+'/'+path,{
    method,redirect:'error',signal:AbortSignal.timeout(15000),
    headers:{'content-type':'application/json'},body:JSON.stringify(body)
  });
  assert.equal(res.status,status,method+' '+path);
  return res.json();
}
const profile=revision=>vectorProfile({model:'manuals',revision,preprocessing:'plain',dimension:2});
const v1=profile('1'), v2=profile('2');
assert.notEqual(v1.field,v2.field);
assert.notEqual(v1.field,vectorProfile({model:'manuals',revision:'1',preprocessing:'fold',dimension:2}).field);
assert.throws(()=>profile(''));
assert.throws(()=>v1.embed([1]));
assert.throws(()=>v1.embed([1,1e100]));
assert.throws(()=>v1.query(v2.embed([1,0]),2));
assert.throws(()=>v1.query(v1.embed([1,0]),0));
const a='old-'+id,b='new-'+id,c='copy-'+id;
async function load(index,p,points){
  await call('PUT',index,{mappings:{properties:{...p.properties,title:{type:'text'},code:{type:'keyword'},section:{type:'keyword'}}}});
  owned.push(index);
  for(const [key,title] of [['a','paper jam'],['b','ink replacement']]){
    await call('PUT',index+'/_doc/'+key,{title,code:'REF-'+key,section:key==='a'?'repair':'supplies',...p.embed(points[key])},201);
  }
}
async function search(index,p,status=200){
  const result=await call('POST',index+'/_search',p.query(p.embed([1,0]),2),status);
  if(status===200)return result.hits.hits.map(hit=>hit._id);
}
async function switchTo(from,to){
  const actions=[];
  if(from)actions.push({remove:{index:from,alias}});
  if(to)actions.push({add:{index:to,alias}});
  await call('POST','_aliases',{actions});
}
let active;
try{
  await load(a,v1,{a:[1,0],b:[0,1]});
  await switchTo(null,a); active=a;
  assert.deepEqual(await search(alias,v1),['a','b']);
  const point=v1.embed([1,0]);
  const ids=async body=>(await call('POST',alias+'/_search',body)).hits.hits.map(h=>h._id);
  const scope={section:'supplies'};
  assert.deepEqual(await ids(v1.hybrid(point,2,{title:'How can I clear a blocked sheet?'})),['a','b']);
  assert.deepEqual(await ids(v1.hybrid(point,2,{code:'REF-b'})),['b','a']);
  assert.deepEqual(await ids({query:{term:{code:'REF-b'}}}),['b']);
  assert.deepEqual(await ids(v1.hybrid(point,2,{title:'paper jam'},scope)),['b']);
  assert.deepEqual(await ids(v1.query(point,2,scope)),['b']);
  assert.deepEqual(await ids(v1.hybrid(point,2,{code:'REF-a'},{section:'empty'})),[]);
  assert.throws(()=>v1.hybrid(v2.embed([1,0]),2,{title:'paper jam'}));
  for(const bad of [{},{title:' '},{title:'x',code:'y'},{title:1},null]){
    assert.throws(()=>v1.hybrid(point,2,bad));
  }
  for(const bad of [{},null,{section:['repair']},{section:'x',code:'y'},{units:1.5}]){
    assert.throws(()=>v1.hybrid(point,2,{title:'test'},bad));
    assert.throws(()=>v1.query(point,2,bad));
  }
  await search(alias,v2,400);
  const copy=await call('POST','_reindex',{source:{index:a},dest:{index:c}});
  owned.push(c);
  assert.equal(copy.created,2);
  assert.deepEqual(await search(c,v1),['a','b']);
  await search(c,v2,400);
  await load(b,v2,{a:[0,1],b:[1,0]});
  await call('PUT',b+'/_doc/stale',v1.embed([1,0]),400);
  assert.equal((await call('GET',b+'/_count')).count,2);
  await switchTo(a,b); active=b;
  await search(alias,v1,400);
  assert.deepEqual(await search(alias,v2),['b','a']);
  await switchTo(b,a); active=a;
  assert.deepEqual(await search(alias,v1),['a','b']);
  await search(alias,v2,400);
  console.log('Versioned vector fields: same dimensions, copy, stale reads and writes, switch and rollback passed');
}finally{
  if(active)await switchTo(active,null);
  for(const name of owned)await call('DELETE',name);
}
