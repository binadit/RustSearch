import assert from 'node:assert/strict';
import {shardPlan,readCopies,countCopies,searchCopies} from '../tools/shard-plan.mjs';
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
const rows=ids.map((id,i)=>({id,kind:i%3?'active':'other',rank:i%7,shard:original.route(id).shard}));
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
        id:{type:'keyword'},shard:{type:'long'},rank:{type:'long'},kind:{type:'keyword'}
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
  async function read(node,index,body){
    const {reader,send}=clients.get(node);
    return send(reader,'POST','/'+index+'/_mget',body,true);
  }
  async function count(node,index,body){
    const {reader,send}=clients.get(node);
    return send(reader,'POST','/'+index+'/_count',body);
  }
  const countError={message:'Shard count incomplete'};
  async function search(node,index,body){
    const {reader,send}=clients.get(node);
    return send(reader,'POST','/'+index+'/_search',body,true);
  }
  const query={kind:'active',size:10};
  const selected=rows.filter(x=>x.kind===query.kind).sort((a,b)=>a.rank-b.rank || Buffer.compare(Buffer.from(a.id),Buffer.from(b.id)));
  const expected={total:selected.length,hits:selected.slice(0,10).map(source=>({id:source.id,source}))};
  const incomplete={message:'Shard search incomplete'};
  async function verify(plan){
    const docs=await readCopies(plan,'items',ids,read);
    assert.deepEqual(docs,rows);
    assert.deepEqual(await searchCopies(plan,'items',query,search),expected);
    assert.equal(await countCopies(plan,'items',count),256);
  }
  async function rehearse(){
    for(const name of names)await place(name,rows.filter(row=>original.route(row.id).nodes.includes(name)));
    await verify(original);
    const needed=rows.filter(row=>expanded.route(row.id).nodes.includes('west'));
    const refused={message:'Shard read incomplete'};
    await assert.rejects(readCopies(expanded,'items',ids,read),refused);
    await assert.rejects(countCopies(expanded,'items',count),countError);
    await assert.rejects(searchCopies(expanded,'items',query,search),incomplete);
    await place('west',needed);
    await verify(expanded);
    await verify(original);
    await assert.rejects(countCopies(original,'other',count),countError);
    await assert.rejects(readCopies(original,'other',ids,read),refused);
    const {send,admin}=clients.get('west');
    await assert.rejects(searchCopies(expanded,'other',query,search),incomplete);
    const changed=needed.find(row=>row.kind==='active');
    assert.equal((await send(admin,'PUT','/items/_doc/'+changed.id,{...changed,rank:-1})).status,200);
    await assert.rejects(searchCopies(expanded,'items',query,search),incomplete);
    assert.equal((await send(admin,'PUT','/items/_doc/'+changed.id,{...changed,shard:63-changed.shard})).status,200);
    await assert.rejects(readCopies(expanded,'items',ids,read),refused);
    await assert.rejects(countCopies(expanded,'items',count),countError);
    await verify(original);
    console.log('Four processes: 512 initial copies,',needed.length,'new copies, expansion and rollback verified.');
  }
  await start([...names,'west']);
}

const sample={_id:'x',_index:'items',found:true,_source:{n:1}};
const raw=doc=>Buffer.from(JSON.stringify({docs:[doc]}));
const denied={message:'Shard read incomplete'};
for(const bytes of [
  raw({...sample,_id:'y'}),raw({...sample,_index:'other'}),raw({...sample,error:{}}),
  raw({...sample,found:false}),raw({...sample,_source:null}),raw({...sample,_source:{n:1.5}}),
  Buffer.from(raw(sample).toString().replace('"n":1','"n":0,"n":1')),
  Buffer.from(raw(sample).toString().replace('"n":1','"n":1.000000000000000001')),
  Buffer.from('{"docs":[]}'),Buffer.from([255]),Buffer.alloc(4*1024*1024+1)
]){
  await assert.rejects(readCopies(original,'items',['x'],async()=>({status:200,body:bytes})),denied);
}
for(const invalid of [[],['x','x'],[...ids,'one-too-many'],['']]){
  let invoked=false;
  await assert.rejects(readCopies(original,'items',invalid,async()=>{invoked=true}),denied);
  assert.equal(invoked,false);
}
assert.deepEqual(await readCopies(original,'items',['x'],async()=>({status:200,body:raw(sample)})),[{n:1}]);
console.log('All-copy reads refused 11 incomplete or ambiguous replies and 4 invalid batches.');

const countResult=count=>({status:200,body:{count,_shards:{total:1,successful:1,failed:0}}});
const countFailure={message:'Shard count incomplete'};
let calls=0;
assert.equal(await countCopies(original,'items',async (node,index,body)=>{
  const shard=Math.floor(calls++/2);
  assert.deepEqual(body,{query:{range:{shard:{gte:shard,lte:shard}}}});
  return countResult(shard);
}),2016);
assert.equal(calls,128);
for(const reply of [countResult(-1),countResult(1.5),countResult(2**53),{status:403,body:null},
  {status:200,body:{count:1,_shards:{total:1,successful:0,failed:1}}}]){
  await assert.rejects(countCopies(original,'items',async()=>reply),countFailure);
}
await assert.rejects(countCopies(original,'items',async()=>countResult(Number.MAX_SAFE_INTEGER)),countFailure);
calls=0;
await assert.rejects(countCopies(shardPlan(names,128,3),'items',async()=>{calls++}),countFailure);
assert.equal(calls,0);
console.log('64 logical counts across 128 placements, partial replies, overflow and request cap verified.');

const single=shardPlan(names,1,2);
const hits=['a','z'].map(id=>({_index:'items',_id:id,sort:[1,id],_source:{kind:'active',shard:0,rank:1}}));
const complete={timed_out:false,took:1,_shards:{total:1,successful:1,failed:0},
  hits:{total:{value:2,relation:'eq'},hits}};
const searchReply=value=>({status:200,body:Buffer.from(JSON.stringify(value))});
const options={kind:'active',size:2};
const fail={message:'Shard search incomplete'};
for(const modify of [
  r=>r.timed_out=true,r=>r._shards.failed=1,r=>r.hits.total.relation='gte',
  r=>r.hits.hits.reverse(),r=>r.hits.hits.pop(),r=>r.hits.hits[1]=r.hits.hits[0],
  r=>r.hits.hits[0]._index='other',r=>r.hits.hits[0]._source.kind='other',
  r=>r.hits.hits[0]._source.shard=1,r=>r.hits.hits[0].sort[0]=5,
  r=>r.hits.hits[0]._source.changed=true,r=>r.hits.total.value=3
]){
  const broken=structuredClone(complete);
  modify(broken);
  let reads=0;
  await assert.rejects(searchCopies(single,'items',options,async()=>searchReply(reads++?broken:complete)),fail);
}
assert.deepEqual((await searchCopies(single,'items',options,async()=>searchReply(complete))).hits.map(x=>x.id),['a','z']);
console.log('Sorted search verified ties and 12 second-copy failures without partial output.');
