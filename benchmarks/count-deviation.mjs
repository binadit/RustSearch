import assert from 'node:assert/strict';
import {countDeviation} from '../tools/count-deviation.mjs';
import {withReader} from './private-reader.mjs';

const target={index:'events',service:'checkout',hour:'2024-03-01T00:00:00Z'};
const settings={history:3,minimum:2,multiple:3};
const hours=['2024-02-29T21:00:00Z','2024-02-29T22:00:00Z','2024-02-29T23:00:00Z',target.hour];
const scan=countDeviation(target,settings);
const ok=count=>({status:200,body:{count,_shards:{total:1,successful:1,failed:0}}});
const expected=(event,count,median=3,mad=1)=>({event,count,median,mad});
for(const patch of [{history:1},{history:4},{history:33},{minimum:0},{minimum:1.5},
  {multiple:0},{multiple:'2'},{multiple:Number.MAX_SAFE_INTEGER+1},{extra:true}]){
  assert.throws(()=>countDeviation(target,{...settings,...patch}),TypeError);
}
for(const patch of [{hour:'2023-02-29T00:00:00Z'},{hour:'2024-02-29T00:01:00Z'},
  {hour:null},{service:''},{index:'*'},{extra:true}]){
  assert.throws(()=>countDeviation({...target,...patch},settings),TypeError);
}
async function replay(values){
  let i=0;
  const result=await scan(({index,body})=>{
    assert.equal(index,target.index);
    assert.deepEqual(body.query.bool.filter,[{term:{service:'checkout'}},{term:{utc_hour:hours[i]}}]);
    return ok(values[i++]);
  });
  assert.equal(i,4);
  return result;
}
assert.deepEqual(await replay([4,2,3,6]),expected('high',6));
assert.deepEqual(await replay([4,2,3,5]),expected('quiet',5));
assert.deepEqual(await replay([4,2,3,0]),expected('low',0));
assert.deepEqual(await replay([2,100,2,3]),expected('quiet',3,2,0));
assert.deepEqual(await replay([2,100,2,4]),expected('high',4,2,0));
const max=Number.MAX_SAFE_INTEGER;
assert.deepEqual(await replay([0,2**52,max,0]),expected('quiet',0,2**52,2**52-1));
for(const invalid of [{...ok(0),status:403},{...ok(0),status:429},ok(-1),null,
  {status:200,body:{count:0,_shards:{total:1,successful:0,failed:1}}}]){
  let calls=0;
  assert.deepEqual(await scan(()=>++calls===2?invalid:ok(2)),{event:'unknown'});
  assert.equal(calls,2);
}
assert.deepEqual(await scan(()=>{throw new Error('PRIVATE')}),{event:'unknown'});
let reads=0;
const longest=countDeviation(target,{...settings,history:31});
assert.deepEqual(await longest(()=>ok(++reads)),expected('quiet',32,16,8));
assert.equal(reads,32);
console.log('Hourly counts passed high, low, quiet, zero spread, incomplete reads and settings.');

if(process.argv[2])await withReader(process.argv[2],target.index,async({admin,reader,send})=>{
  const mapping={mappings:{properties:{service:{type:'keyword'},utc_hour:{type:'keyword'}}}};
  for(const name of ['events','other'])assert.equal((await send(admin,'PUT','/'+name,mapping)).status,200);
  const read=({index,body})=>send(reader,'POST','/'+index+'/_count',body);
  let id=0;
  async function add(utc_hour,service=target.service){
    assert.equal((await send(admin,'PUT','/events/_doc/'+(++id),{utc_hour,service})).status,201);
  }
  for(const [i,n] of [4,2,3,5].entries())for(let j=0;j<n;j++)await add(hours[i]);
  await add(target.hour,'shipping');
  assert.deepEqual(await scan(read),expected('quiet',5));
  const other=countDeviation({...target,index:'other'},settings);
  let status;
  assert.deepEqual(await other(async request=>{
    const reply=await read(request);
    status=reply.status;
    return reply;
  }),{event:'unknown'});
  assert.equal(status,403);
  await add(target.hour);
  assert.deepEqual(await scan(read),expected('high',6));
  console.log('Private reader passed quiet, 403 unknown and high with another service excluded.');
});
