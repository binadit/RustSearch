import assert from 'node:assert/strict';
import {withReader} from './private-reader.mjs';

assert.equal(process.argv.length,3);
await withReader(process.argv[2],'items',async({admin,reader,send})=>{
  const record={label:'sample',amount:3,internal:'hidden'};
  const path='/items/_source/one';
  async function put(id,body){
    const reply=await send(admin,'PUT','/items/_doc/'+id,body);
    assert.ok([200,201].includes(reply.status));
  }
  assert.equal((await send(admin,'PUT','/another/_doc/one',record)).status,201);
  for(const action of ['add','remove']){
    const actions=[{[action]:{index:'another',alias:'items'}}];
    assert.equal((await send(admin,'POST','/_aliases',{actions})).status,200);
    assert.equal((await send(reader,'GET',path)).status,403);
  }
  await put('one',record);
  await put('two',record);
  assert.deepEqual(await send(reader,'GET',path),{status:200,body:{amount:3,label:'sample'}});
  assert.deepEqual((await send(admin,'GET',path)).body,record);
  for(const other of ['/items/_source/two','/items/_doc/one','/items/_count',
    '/items/_search','/items/_mapping','/items/_mget','/other/_source/one',path+'?pretty']){
    assert.equal((await send(reader,'GET',other)).status,403);
  }
  assert.equal((await send(reader,'PUT','/items/_doc/one',record)).status,403);
  await put('one',{...record,label:['sample','hidden']});
  assert.equal((await send(reader,'GET',path)).status,403);
  await put('one',{amount:4,internal:'hidden'});
  assert.equal((await send(reader,'GET',path)).status,403);
  await put('one',{...record,amount:5});
  assert.deepEqual((await send(reader,'GET',path)).body,{amount:5,label:'sample'});
},'source:items:one:label,amount');
console.log('Scoped source grant passed selected scalars, second ID, disallowed routes and field changes.');
