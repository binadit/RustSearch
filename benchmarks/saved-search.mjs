import {withReader} from './private-reader.mjs';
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
const terms=[...source.filter,{query:{term:{region:'north'}}}];
const filtered=filter=>withSource(JSON.stringify({...source,filter}));
assert.deepEqual(run(filtered(terms),0),{size:10,query:{bool:{filter:terms.map(t=>t.query)}}});
const exclude={...terms[1],meta:{disabled:false,negate:true}};
const mixed=[terms[0],exclude];
assert.deepEqual(run(filtered(mixed),0),{size:10,query:{bool:{filter:[terms[0].query],must_not:[terms[1].query]}}});
run(filtered([exclude]));
for(const meta of [null,{}, {disabled:true,negate:true},{disabled:false,negate:'false'},
  {disabled:false,negate:true,alias:'PRIVATE'},{disabled:false}]){
  run(filtered([terms[0],{...exclude,meta}]));
}
const eight=Array.from({length:8},(_,i)=>({query:{term:{['field'+i]:'yes'}}}));
assert.equal(run(filtered(eight),0).query.bool.filter.length,8);
run(filtered([...eight,...source.filter]));
run(filtered([...terms,{query:{term:{region:'south'}}}]));
run(filtered([...terms,{query:{term:{kind:'PRIVATE'}},meta:{negate:true}}]));
run(filtered([...terms,{query:{range:{price:{gt:0}}}}]));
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

const args=process.argv.slice(2);
if(args[0]==='--private'){
  assert.equal(args.length,2);
  await withReader(args[1],'tickets',async({admin,reader,send})=>{
    const mapping={mappings:{properties:{state:{type:'keyword'},region:{type:'keyword'}}}};
    for(const index of ['tickets','separate']){
      assert.equal((await send(admin,'PUT','/'+index,mapping)).status,200);
      for(const region of ['north','south']){
        assert.equal((await send(admin,'PUT','/'+index+'/_doc/'+region,{state:'open',region})).status,201);
      }
    }
    for(const [filters,expected] of [[terms,'north'],[mixed,'south']]){
      const body=run(filtered(filters),0);
      const result=await send(reader,'POST','/tickets/_search',body);
      assert.equal(result.status,200);
      assert.deepEqual(result.body.hits.hits.map(x=>[x._index,x._id]),[['tickets',expected]]);
      assert.equal((await send(reader,'POST','/separate/_search',body)).status,403);
    }
    const cat='/_cat/indices?format=json';
    assert.equal((await send(reader,'GET','/_dashboard',undefined,true)).status,200);
    assert.equal((await send(reader,'GET',cat)).status,403);
    assert.deepEqual((await send(admin,'GET',cat)).body.map(x=>x.index).sort(),['separate','tickets']);
    console.log('Private saved views passed both filters, second-index refusal and separate overview permissions.');
  });
}else for(const port of args){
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
  await call('PUT','',{mappings:{properties:{state:{type:'keyword'},region:{type:'keyword'}}}},200);
  try{
    await call('PUT','/_create/a?refresh=true',{state:'open',region:'north'},201);
    await call('PUT','/_create/b?refresh=true',{state:'closed',region:'north'},201);
    await call('PUT','/_create/c?refresh=true',{state:'open',region:'south'},201);
    await call('PUT','/_create/d?refresh=true',{state:'open'},201);
    const bound={...pattern,attributes:{title:index}};
    for(const [filter,ids] of [[source.filter,['a','c','d']],[terms,['a']],[terms.toReversed(),['a']],
      [mixed,['c','d']],[mixed.toReversed(),['c','d']],
      [[terms[0],{...exclude,meta:{disabled:false,negate:false}}],['a']]]){
      const saved={...search,attributes:{...search.attributes,kibanaSavedObjectMeta:{
        searchSourceJSON:JSON.stringify({...source,filter})}}};
      const candidate=run(rows(saved,bound),0,index);
      const result=await call('POST','/_search',candidate,200);
      assert.equal(result.hits.total.value,ids.length);
      assert.deepEqual(result.hits.hits.map(hit=>hit._id).sort(),ids);
    }
    console.log(port,'Saved search terms selected the expected ticket IDs in both orders');
  } finally {
    await call('DELETE','',undefined,200);
  }
}
