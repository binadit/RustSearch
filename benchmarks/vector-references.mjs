// Independent raw HTTP oracle: a hybrid candidate cannot verify a reference.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const port=process.argv[2];
assert.ok(process.argv.length===3 && /^[1-9]\d{0,4}$/.test(port) && +port<=65535);
const base='http://127.0.0.1:'+port+'/references-'+randomUUID();
async function call(method,path,body,status=200){
  const res=await fetch(base+path,{method,headers:{'content-type':'application/json'},
    body:JSON.stringify(body),redirect:'error',signal:AbortSignal.timeout(15000)});
  assert.equal(res.status,status,method+' '+path);
  return res.json();
}
const manuals=[
  ['paper','P-041','Remove jammed paper',[1,0,0]],
  ['toner','P-014','Replace toner cartridge',[0,1,0]],
  ['feed','P-140','Clean feed rollers',[0,0,1]]
];
const questions=[
  ['How can I clear a blocked sheet?',[0.875,0,0.125],'paper'],
  ['Why is the print too faint?',[0.125,0.875,0],'toner'],
  ['What if pages keep slipping?',[0,0.125,0.875],'feed']
];
async function ids(query){
  const {hits}=await call('POST','/_search',{size:3,query});
  assert.equal(hits.total.value,hits.hits.length);
  return hits.hits.map(hit=>hit._id);
}
await call('PUT','',{mappings:{properties:{
  code:{type:'keyword'},title:{type:'text'},point:{type:'knn_vector',dimension:3}
}}});
try{
  for(const [id,code,title,point] of manuals){
    await call('PUT','/_create/'+id+'?refresh=true',{code,title,point},201);
  }
  for(const [question,vector,target] of questions){
    const fused=text=>ids({rustsearch_rrf:{text,knn:{point:{vector,k:3}}}});
    assert.deepEqual(await ids({match:{title:{query:question,operator:'or'}}}),[]);
    assert.equal((await fused({title:question}))[0],target);
    // Each lexical reference must outrank even a conflicting vector.
    for(const [id,code] of manuals){
      assert.equal((await fused({code}))[0],id);
      assert.deepEqual(await ids({term:{code}}),[id]);
    }
    const missing='P-410';
    assert.equal((await fused({code:missing}))[0],target);
    assert.deepEqual(await ids({term:{code:missing}}),[]);
  }
  console.log('Verified three lexical gaps, nine reference pairs and three missing references');
}finally{await call('DELETE','');}
