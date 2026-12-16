import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {percolator,searchTemplate} from '../tools/search-template.mjs';

const fields={brand:'keyword',stock:'boolean',cents:'lte'};
const rules={
  standard:{brand:'Nova',stock:true,cents:1000},
  premium:{brand:'Nova',stock:true,cents:2000},
  unavailable:{brand:'Nova',stock:false,cents:1000},
  sale:{brand:'nova',stock:true,cents:0}
};
const events=[
  [{brand:'Nova',stock:true,cents:1000},['standard','premium']],
  [{brand:'Nova',stock:true,cents:1001},['premium']],
  [{brand:'Nova',stock:true,cents:2001},[]],
  [{brand:'Nova',stock:false,cents:800},['unavailable']],
  [{brand:'nova',stock:true,cents:0},['sale']],
  [{brand:'Nova',stock:true},[]],
  [{},[]]
];
const spec={index:'offers',fields,size:10};
const copy=structuredClone(rules);
const match=percolator(structuredClone(spec),copy);
copy.standard.cents=0;
for(const [event,expected] of events)assert.deepEqual(match(event),expected);
for(const event of [{stock:1},{brand:['Nova']},{cents:2.5},{stock:null},{cents:2**53},{other:0}]){
  assert.throws(()=>match(event),TypeError);
}
assert.throws(()=>match(Object.defineProperty({},'brand',{get(){assert.fail();}})),TypeError);
assert.throws(()=>percolator({...spec,fields:{brand:'match'}},{a:{brand:'A'}}),TypeError);
assert.throws(()=>percolator(spec,{a:{stock:true}}),TypeError);
assert.throws(()=>percolator(spec,Object.fromEntries(Array.from({length:257},(_,i)=>['a'+i,rules.sale]))),TypeError);
console.log('Percolation validation and seven incoming documents passed');

for(const [position,port] of process.argv.slice(2).entries()){
  assert.ok(/^[1-9]\d{0,4}$/.test(port) && +port<=65535 && position<=1);
  const native=position===1;
  const index='alerts-'+randomUUID();
  async function call(method,path,body,status=200){
    const res=await fetch('http://127.0.0.1:'+port+'/'+index+path,{
      method,headers:{'content-type':'application/json'},body:JSON.stringify(body),
      redirect:'error',signal:AbortSignal.timeout(15000)
    });
    assert.equal(res.status,status,method+' '+path);
    return res.json();
  }
  const properties={brand:{type:'keyword'},stock:{type:'boolean'},cents:{type:'long'}};
  if(native)properties.rule={type:'percolator'};
  await call('PUT','',{mappings:{properties}});
  try{
    const render=searchTemplate({...spec,index});
    for(const [i,[event]] of events.entries()){
      await call('PUT','/_create/'+i+'?refresh=true',event,201);
    }
    for(const [name,params] of Object.entries(rules)){
      const {body}=render(params);
      const {hits}=await call('POST','/_search',body);
      assert.deepEqual(hits.hits.map(h=>h._id).sort(),
        events.flatMap(([event],i)=>match(event).includes(name)?[String(i)]:[]));
      if(native)await call('PUT','/_create/'+name+'?refresh=true',{rule:body.query},201);
    }
    if(native)for(const [document] of events){
      const {hits}=await call('POST','/_search',{query:{percolate:{field:'rule',document}}});
      assert.deepEqual(hits.hits.map(h=>h._id).sort(),match(document).sort());
    }
    console.log(port,'4 forward queries verified',native?'and 7 native percolations':'');
  }finally{
    await call('DELETE','');
  }
}
