import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';

const ref='kibanaSavedObjectMeta.searchSourceJSON.index';
const source={indexRefName:ref,query:{language:'kuery',query:''},filter:[{query:{term:{state:'open'}}}]};
const search={type:'search',id:'s',references:[{name:ref,type:'index-pattern',id:'p'}],
  attributes:{title:'PRIVATE',columns:['_source'],sort:[],kibanaSavedObjectMeta:{searchSourceJSON:JSON.stringify(source)}}};
const pattern={type:'index-pattern',id:'p',references:[],attributes:{title:'tickets'}};
function run(input,code=2,index='tickets'){
  const r=spawnSync(process.execPath,['tools/saved-search.mjs',index],{input,encoding:'utf8'});
  assert.equal(r.status,code,r.stderr);
  assert(!r.stderr.includes('PRIVATE'));
  if(code) assert.equal(r.stdout,'');
  else return JSON.parse(r.stdout);
}
const rows=(s=search,p=pattern)=>[s,p].map(v=>JSON.stringify(v)).join('\r\n')+'\n';
assert.deepEqual(run(rows(),0),{size:10,query:{term:{state:'open'}}});
const withSource=x=>rows({...search,attributes:{...search.attributes,kibanaSavedObjectMeta:{searchSourceJSON:x}}});
assert.deepEqual(run(withSource(JSON.stringify({...source,filter:[]})),0),{size:10,query:{match_all:{}}});
for(const patch of [{indexRefName:'other'},{query:{language:'kuery',query:'PRIVATE'}},{sort:[]},
  {filter:[...source.filter,...source.filter]},{filter:[{...source.filter[0],meta:{negate:true}}]},
  {filter:[{query:{term:{state:1}}}]},{filter:[{query:{term:{state:'x',tag:'y'}}}]}]){
  run(withSource(JSON.stringify({...source,...patch})));
}
for(const patch of [{timeFieldName:'created'},{title:'tickets*'},{title:'other'},{sourceFilters:'["PRIVATE"]'}])
  run(rows(search,{...pattern,attributes:{...pattern.attributes,...patch}}));
run(rows(search,{...pattern,id:'other'}));
run(rows({...search,attributes:{...search.attributes,sort:[['state','desc']]}}));
run(rows()+rows());
run(withSource(JSON.stringify(source).replace('"filter":','"filter":[],"filter":')),1);
run(rows().replace('"type":','"type":"search","type":'),1);
run('PRIVATE'.repeat(160000),1);
console.log('Saved search candidates, reference binding, unsupported settings and invalid input verified');

if(process.argv.length===3){
  const port=process.argv[2];
  assert.match(port,/^[1-9][0-9]{0,4}$/);
  const index='saved-'+crypto.randomUUID();
  async function call(method,path,body,status){
    const r=await fetch('http://127.0.0.1:'+port+'/'+index+path,{
      method,redirect:'error',signal:AbortSignal.timeout(10000),
      headers:{'content-type':'application/json'},body:JSON.stringify(body)
    });
    assert.equal(r.status,status);
    return r.json();
  }
  await call('PUT','',{mappings:{properties:{state:{type:'keyword'}}}},200);
  await call('PUT','/_create/a',{state:'open'},201);
  await call('PUT','/_create/b',{state:'closed'},201);
  const candidate=run(rows(search,{...pattern,attributes:{title:index}}),0,index);
  const result=await call('POST','/_search',candidate,200);
  assert.equal(result.hits.total.value,1);
  assert.equal(result.hits.hits[0]._id,'a');
  console.log('Saved search term selected only the expected ticket');
}
