import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {searchTemplate} from '../tools/search-template.mjs';

const fields={title:'match',brand:'keyword',stock:'boolean',cents:'lte'};
const spec={index:'offers',size:5,fields:{...fields}};
const render=searchTemplate(spec);
const params={title:'blue shoe',brand:'Nova',stock:true,cents:1000};
spec.index='other';
spec.fields.title='keyword';
const expected={index:'offers',body:{size:5,query:{bool:{
  must:[{match:{title:{query:'blue shoe',operator:'and'}}}],
  filter:[{term:{brand:'Nova'}},{term:{stock:true}},{range:{cents:{lte:1000}}}]
}}}};
assert.deepEqual(render(params),expected);
const first=render(params);
first.body.query.bool.filter.length=0;
assert.deepEqual(render(params),expected);
const literal='"} {{index}} {"match_all":{}';
assert.equal(render({...params,brand:literal}).body.query.bool.filter[0].term.brand,literal);
for(const patch of [{index:'all,*'},{index:'a/b'},{size:0},{size:101},{query:{}},{fields:{}},
  {fields:{'bad.name':'keyword'}},{fields:{title:'script'}},
  {fields:Object.fromEntries(Array.from({length:9},(_,i)=>['x'+i,'keyword']))}]){
  assert.throws(()=>searchTemplate({...spec,...patch}),TypeError);
}
for(const patch of [{title:''},{brand:'  '},{brand:'é'.repeat(129)},{brand:'\ud800'},
  {title:{query:'other'}},{stock:'true'},{cents:0.1},{cents:2**53},{cents:null},
  {index:'other'},{size:50},{extra:1}]){
  assert.throws(()=>render({...params,...patch}),TypeError);
}
assert.throws(()=>render({brand:'Nova'}),TypeError);
assert.throws(()=>render(Object.create(params)),TypeError);
assert.throws(()=>render(Object.defineProperty({...params},'stock',{get(){assert.fail();}})),TypeError);
console.log('Search template parameter checks passed');

for(const port of process.argv.slice(2)){
  assert.ok(/^[1-9]\d{0,4}$/.test(port) && +port<=65535);
  const index='offers-'+randomUUID();
  const url='http://127.0.0.1:'+port+'/'+index;
  async function call(method,path,body,status=200){
    const res=await fetch(url+path,{method,headers:{'content-type':'application/json'},
      body:JSON.stringify(body),redirect:'error',signal:AbortSignal.timeout(15000)});
    assert.equal(res.status,status,method+' '+path);
    return res.json();
  }
  await call('PUT','',{mappings:{properties:{
    title:{type:'text'},brand:{type:'keyword'},stock:{type:'boolean'},cents:{type:'long'}
  }}});
  try{
    const offers={a:{},b:{title:'blue boot'},c:{brand:'nova'},d:{cents:1001},
      e:{stock:false},f:{brand:literal}};
    for(const [id,patch] of Object.entries(offers)){
      await call('PUT','/_create/'+id+'?refresh=true',{...params,...patch},201);
    }
    const query=searchTemplate({index,fields,size:10});
    async function check(request,ids){
      assert.equal(request.index,index);
      const {hits}=await call('POST','/_search',request.body);
      assert.equal(hits.total.value,ids.length);
      assert.deepEqual(hits.hits.map(hit=>hit._id).sort(),ids);
    }
    await check(query(params),['a']);
    await check(query({...params,stock:false}),['e']);
    await check(query({...params,cents:999}),[]);
    await check(query({...params,cents:1001}),['a','d']);
    await check(query({...params,brand:literal}),['f']);
    await check(searchTemplate({index,size:10,fields:{title:'match'}})({title:'blue shoe'}),['a','c','d','e','f']);
    await check(searchTemplate({index,size:10,fields:{stock:'boolean'}})({stock:false}),['e']);
    console.log(port,'7 template result sets verified');
  }finally{
    await call('DELETE','');
  }
}
