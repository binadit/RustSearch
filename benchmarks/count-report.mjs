import assert from 'node:assert/strict';
import {withReader} from './private-reader.mjs';
import {countReport} from '../tools/count-report.mjs';

const spec={index:'tickets',fields:{state:'keyword',zone:'keyword'}};
const rows={
  open:{state:'open',zone:'north'},
  absent:{state:'archived',zone:'north'},
  closed:{state:'closed',zone:'north'}
};
const expected={index:'tickets',rows:[
  {name:'absent',count:0},{name:'closed',count:1},{name:'open',count:2}
]};
const ok=count=>({status:200,body:{count,_shards:{total:1,successful:1,failed:0}}});
const mutable=structuredClone({spec,rows});
const run=countReport(mutable.spec,mutable.rows);
mutable.spec.index='other';
mutable.rows.open.zone='south';
delete mutable.rows.absent;
for(const invalid of [{},null,[],{invalid:{}},{...rows,'bad name':rows.open},
  {open:{...rows.open,tenant:'unexpected'}},
  Object.fromEntries(Array.from({length:33},(_,i)=>['r'+i,rows.open]))]){
  assert.throws(()=>countReport(spec,invalid),TypeError);
}
for(const invalid of [{...spec,index:'other,*'},{...spec,fields:{state:'match',zone:'keyword'}},
  {...spec,extra:true}])assert.throws(()=>countReport(invalid,rows),TypeError);

async function verify(plan){
  let calls=0;
  const result=await plan(({index,body})=>{
    const {name,count}=expected.rows[calls++];
    assert.equal(index,'tickets');
    assert.deepEqual(body,{query:{bool:{filter:[
      {term:{state:rows[name].state}},{term:{zone:'north'}}
    ]}}});
    body.query.bool.filter.length=0;
    return ok(count);
  });
  assert.equal(calls,3);
  assert.equal(JSON.stringify(result),JSON.stringify(expected));
}
await verify(run);
await verify(countReport(spec,Object.fromEntries(Object.entries(rows).reverse())));
const failures=[null,ok(-1),ok(2**53),ok('0'),{status:200,body:{count:0}},
  {status:200,body:{...ok(0).body,timed_out:true}},
  {status:200,body:{count:0,_shards:{total:2,successful:1,failed:1}}},
  ...[401,403,404,429,500].map(status=>({...ok(0),status})),
  ()=>{throw new Error('PRIVATE')}];
for(const failure of failures){
  let calls=0;
  let output;
  await assert.rejects(async()=>{
    output=await run(async()=>{
      if(++calls===1)return ok(123);
      return typeof failure==='function'?failure():failure;
    });
  },{message:'Count report unavailable'});
  assert.equal(calls,2);
  assert.equal(output,undefined);
}
await verify(run);
console.log('Count report passed stable order, complete retries and',failures.length,'mid-report failures.');

if(process.argv[2])await withReader(process.argv[2],'tickets',async({admin,reader,send})=>{
  const put=async(path,body,status)=>assert.equal((await send(admin,'PUT',path,body)).status,status);
  const mapping={mappings:{properties:{state:{type:'keyword'},zone:{type:'keyword'}}}};
  await put('/tickets',mapping,200);
  await put('/other',mapping,200);
  const docs=[rows.open,rows.closed,rows.open,{state:'open',zone:'south'},{state:'open'}];
  for(const [id,doc] of docs.entries())await put('/tickets/_doc/'+id,doc,201);
  const read=({index,body})=>send(reader,'POST','/'+index+'/_count',body);
  assert.deepEqual(await run(read),expected);
  const denied=countReport({...spec,index:'other'},rows);
  let status;
  await assert.rejects(denied(async candidate=>{
    const result=await read(candidate);
    status=result.status;
    return result;
  }),{message:'Count report unavailable'});
  assert.equal(status,403);
  assert.deepEqual(await run(read),expected);
  console.log('Private reader reproduced 0/1/2 twice and refused another existing index.');
});
