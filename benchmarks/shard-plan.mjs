import assert from 'node:assert/strict';
import {shardPlan} from '../tools/shard-plan.mjs';
import {withReader} from './private-reader.mjs';

const names=['east','north','south'];
const original=shardPlan(names,64,2);
const reordered=shardPlan([...names].reverse(),64,2);
const expanded=shardPlan([...names,'west'],64,2);
const moves=original.changes(expanded);
assert.deepEqual(original.changes(reordered),[]);
assert.ok(moves.length>0 && moves.length<64);
for(const {before,after} of moves){
  assert.ok(after.includes('west'));
  assert.deepEqual(after.filter(x=>x!=='west'),before.slice(0,1));
}
assert.deepEqual(expanded.changes(original),moves.map(({shard,before,after})=>({shard,before:after,after:before})));
for(const args of [[[],4,1],[['a','a'],4,1],[['a'],4,2],[['a'],0,1],[['a'],4097,1],[['a'],3,1],[['a'],4,0],[['a/b'],4,1]]){
  assert.throws(()=>shardPlan(...args));
}
assert.throws(()=>original.changes(shardPlan(names,32,2)));
for(const id of ['',null,'x'.repeat(513),'\ud800'])assert.throws(()=>original.route(id));
const ids=Array.from({length:256},(_,i)=>'item-'+i);
const rows=ids.map(id=>({id,shard:original.route(id).shard}));
for(const {id,shard} of rows){
  const route=original.route(id);
  assert.deepEqual(route,reordered.route(id));
  assert.equal(new Set(route.nodes).size,2);
  assert.equal(expanded.route(id).shard,shard);
  assert.deepEqual(expanded.route(id).nodes,moves.find(m=>m.shard===shard)?.after??route.nodes);
}
console.log('Stable routes:',rows.length,'changed placements:',moves.length);
assert.deepEqual(original.route('item-0'),{shard:10,nodes:['north','south']});
assert.throws(()=>original.route('item-0').nodes.reverse());
assert.throws(()=>original.route('é'.repeat(257)));
assert.equal(original.changes(shardPlan(names,64,1)).length,64);

if(process.argv[2]){
  const clients=new Map();
  async function start(remaining){
    if(!remaining.length)return rehearse();
    const [name,...rest]=remaining;
    await withReader(process.argv[2],'items',async client=>{
      clients.set(name,client);
      const {send,admin}=client;
      assert.equal((await send(admin,'PUT','/items',{mappings:{properties:{
        id:{type:'keyword'},shard:{type:'long'}
      }}})).status,200);
      await start(rest);
    });
  }
  async function place(name,records){
    const {admin,send}=clients.get(name);
    const lines=records.flatMap(row=>[JSON.stringify({create:{_id:row.id}}),JSON.stringify(row)]);
    const response=await send(admin,'POST','/items/_bulk?refresh=true',lines.join('\n')+'\n');
    assert.equal(response.status,200);
    assert.equal(response.body.errors,false);
    assert.deepEqual(response.body.items.map(x=>[x.create._id,x.create.status]),records.map(x=>[x.id,201]));
  }
  async function verify(plan){
    for(const [name,{send,reader}] of clients){
      const expected=rows.filter(row=>plan.route(row.id).nodes.includes(name));
      if(!expected.length)continue;
      const response=await send(reader,'POST','/items/_mget',{ids:expected.map(row=>row.id)});
      assert.equal(response.status,200);
      assert.deepEqual(response.body.docs.map(x=>[x._id,x._source]),expected.map(x=>[x.id,x]));
    }
  }
  async function rehearse(){
    for(const name of names)await place(name,rows.filter(row=>original.route(row.id).nodes.includes(name)));
    await verify(original);
    const needed=rows.filter(row=>expanded.route(row.id).nodes.includes('west'));
    await place('west',needed);
    await verify(expanded);
    await verify(original);
    console.log('Four processes: 512 initial copies,',needed.length,'new copies, expansion and rollback verified.');
  }
  await start([...names,'west']);
}
