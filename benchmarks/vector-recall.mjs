// Fixed synthetic coordinates. Compare each shortlist to all eligible documents.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {vectorProfile} from '../tools/vector-profile.mjs';

const port=process.argv[2];
assert.ok(process.argv.length===3 && /^[1-9][0-9]{0,4}$/.test(port) && +port<=65535);
const profile=vectorProfile({model:'synthetic',revision:'1',preprocessing:'raw',dimension:32});
assert.throws(()=>profile.project(32));
const short=profile.project(16);
const example=profile.embed(Array(32).fill(0));
assert.throws(()=>short.search(example,10,9));
assert.throws(()=>short.search(example,10,101));
assert.throws(()=>short.embed({unknown:example[profile.field]}));
const id='recall-'+randomUUID();
const endpoint='http://127.0.0.1:'+port+'/'+id;
async function call(method,path,body,status=200){
  const bulk=typeof body==='string';
  const reply=await fetch(endpoint+path,{method,signal:AbortSignal.timeout(15000),redirect:'error',
    headers:{'content-type':bulk?'application/x-ndjson':'application/json'},
    body:bulk?body:JSON.stringify(body)});
  assert.equal(reply.status,status,method+' '+path);
  return reply.json();
}
let seed=1414;
function point(){
  return Array.from({length:32},()=>{
    seed=(Math.imul(seed,1664525)+1013904223)>>>0;
    return ((seed>>>16)-32768)/32768;
  });
}
const rows=Array.from({length:512},(_,n)=>({key:String(n).padStart(3,'0'),v:point(),
  group:n<3?'rare':n%2?'east':'west'}));
const queries=[rows[0].v,rows[100].v,...Array.from({length:10},point)];
function truth(q,group){
  return rows.filter(r=>!group || r.group===group).map(({key,v})=>({
    key,d:v.reduce((s,x,i)=>s+(x-q[i])**2,0)
  })).sort((a,b)=>a.d-b.d || a.key.localeCompare(b.key)).slice(0,10).map(r=>r.key);
}
await call('PUT','',{mappings:{properties:{...short.properties,group:{type:'keyword'}}}});
try{
  const payload=rows.flatMap(r=>[{index:{_id:r.key}},{group:r.group,...short.embed(profile.embed(r.v))}]);
  const bulk=await call('POST','/_bulk?refresh=true',payload.map(x=>JSON.stringify(x)).join('\n')+'\n');
  assert.equal(bulk.errors,false);
  assert.equal(bulk.items.length,rows.length);
  const totals=[0,0,0];
  let expected=0;
  for(const group of [null,'east','west','rare','absent']){
    const filter=group?{group}:undefined;
    const found=[0,0,0];
    let available=0;
    for(const q of queries){
      const encoded=profile.embed(q);
      const target=truth(q,group);
      available+=target.length;
      const full=await call('POST','/_search',profile.query(encoded,10,filter));
      assert.deepEqual(full.hits.hits.map(h=>h._id),target);
      let previous=0;
      for(const [i,budget] of [10,40,100].entries()){
        const {body,rerank}=short.search(encoded,10,budget,filter);
        const response=await call('POST','/_search',body);
        const result=rerank(response);
        assert.equal(result.length,target.length);
        const ids=result.map(r=>r.id);
        assert.equal(new Set(ids).size,ids.length);
        assert.ok(ids.every(id=>!group || rows[+id].group===group));
        const matched=target.filter(id=>ids.includes(id));
        assert.deepEqual(ids.slice(0,matched.length),matched);
        assert.ok(matched.length>=previous);
        previous=matched.length;
        found[i]+=previous;
        if(!group && q===queries[0] && i===0){
          const hits=response.hits.hits;
          const other=hits[1];
          hits[1]=hits[0];
          assert.throws(()=>rerank(response));
          hits[1]=other;
          const last=hits.pop();
          assert.throws(()=>rerank(response));
          hits.push(last);
          assert.throws(()=>rerank({...response,timed_out:true}));
          hits[0]._source[profile.field][0]+=1;
          assert.throws(()=>rerank(response));
        }
      }
    }
    console.log(JSON.stringify({group,available,found}));
    expected+=available;
    found.forEach((v,i)=>totals[i]+=v);
  }
  assert.equal(expected,396);
  assert.deepEqual(totals,[153,300,381]);
  console.log(JSON.stringify({expected,totals}));
}finally{await call('DELETE','');}
