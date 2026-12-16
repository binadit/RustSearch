import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {once} from 'node:events';
import {mkdtempSync,rmSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {createInterface} from 'node:readline';
import {countAlert} from '../tools/count-alert.mjs';

const settings={threshold:3,recoverAt:1};
const spec={index:'tickets',fields:{state:'keyword'}};
const params={state:'open'};
const success=count=>({status:200,body:{count,_shards:{total:1,successful:1,failed:0}}});
const expected={index:'tickets',body:{query:{bool:{filter:[{term:{state:'open'}}]}}}};
for(const patch of [{threshold:1},{threshold:0},{threshold:1.2},{recoverAt:-1},
  {recoverAt:3},{recoverAt:null},{threshold:2**53},{notify:'unexpected'}]){
  assert.throws(()=>countAlert(spec,params,{...settings,...patch}),TypeError);
}
for(const badSpec of [{...spec,index:'other,*'},{...spec,index:'healthz'},{...spec,fields:{state:'match'}},
  {...spec,extra:'ignored'},{...spec,fields:{}}]){
  assert.throws(()=>countAlert(badSpec,params,settings),TypeError);
}
assert.throws(()=>countAlert(spec,{},settings),TypeError);
const mutable=structuredClone({settings,spec,params});
const tick=countAlert(mutable.spec,mutable.params,mutable.settings);
mutable.spec.index='other';
mutable.params.state='closed';
mutable.settings.threshold=1;
async function observe(reply,event,active){
  const result=await tick(candidate=>{
    assert.deepEqual(candidate,expected);
    candidate.body.query.bool.filter.length=0;
    return reply;
  });
  assert.deepEqual(result,{event,active});
}
await observe(null,'unknown',false);
await observe(success(2),'quiet',false);
await observe(success(3),'trigger',true);
await observe(success(4),'suppressed',true);
for(const invalid of [
  undefined,{},success('0'),success(-1),success(2**53),success(1.5),
  {status:200,body:{count:0}}, {...success(0),status:429},
  {status:200,body:{...success(0).body,timed_out:true}},
  {status:200,body:{...success(0).body,error:'PRIVATE'}},
  {status:200,body:{count:0,_shards:{total:2,successful:1,failed:1}}},
  {status:200,body:{count:0,_shards:{total:1,successful:0,failed:0}}}
])await observe(invalid,'unknown',true);
assert.deepEqual(await tick(()=>{throw new Error('PRIVATE')}),{event:'unknown',active:true});
assert.deepEqual(await tick(async()=>{throw new Error('PRIVATE')}),{event:'unknown',active:true});
let release;
const waiting=tick(()=>new Promise(resolve=>{release=resolve}));
assert.deepEqual(await tick(()=>success(0)),{event:'unknown',active:true});
release(success(2));
assert.deepEqual(await waiting,{event:'suppressed',active:true});
await observe(success(1),'recovered',false);
await observe(success(0),'quiet',false);
await observe(success(3),'trigger',true);
console.log('Count dry run passed trigger, suppression, errors, incomplete results, recovery and rearming.');

if(process.argv[2]){
  const dir=mkdtempSync(join(tmpdir(),'count-alert-'));
  const admin=randomBytes(32).toString('hex'), reader=randomBytes(32).toString('hex');
  try{
    const grants=join(dir,'grants');
    writeFileSync(grants,admin+' admin\n'+reader+' read:tickets\n',{mode:0o600});
    const cli=spawn(process.argv[2],['--data',join(dir,'data'),'--auth-file',grants,'--bind','127.0.0.1:0'],
      {stdio:['ignore','pipe','ignore'],timeout:30000});
    const closed=once(cli,'close');
    try{
      const lines=createInterface({input:cli.stdout});
      const [line]=await once(lines,'line',{signal:AbortSignal.timeout(10000)});
      lines.close();
      const base=/^RustSearch listening on (http:\/\/127\.0\.0\.1:\d+)$/.exec(line)?.[1];
      assert.ok(base);
      async function send(key,method,path,body){
        const res=await fetch(base+path,{method,body:JSON.stringify(body),redirect:'error',
          signal:AbortSignal.timeout(5000),headers:{authorization:'Bearer '+key,'content-type':'application/json'}});
        return {status:res.status,body:res.ok?await res.json():null};
      }
      const read=({index,body})=>send(reader,'POST','/'+index+'/_count',body);
      const put=async(path,body,status)=>assert.equal((await send(admin,'PUT',path,body)).status,status);
      const sample=countAlert(spec,params,settings);
      await put('/tickets',{mappings:{properties:{state:{type:'keyword'}}}},200);
      for(const id of ['a','b','c'])await put('/tickets/_doc/'+id,{state:'open'},201);
      assert.deepEqual(await sample(read),{event:'trigger',active:true});
      const denied=await read({...expected,index:'other'});
      assert.equal(denied.status,403);
      assert.deepEqual(await sample(()=>denied),{event:'unknown',active:true});
      assert.deepEqual(await sample(read),{event:'suppressed',active:true});
      await put('/tickets/_doc/a',{state:'closed'},200);
      assert.deepEqual(await sample(read),{event:'suppressed',active:true});
      await put('/tickets/_doc/b',{state:'closed'},200);
      assert.deepEqual(await sample(read),{event:'recovered',active:false});
      console.log('Private reader passed 3/2/1 counts and denied another index without clearing the alert.');
    }finally{cli.kill();await closed}
  }finally{rmSync(dir,{recursive:true,force:true})}
}
