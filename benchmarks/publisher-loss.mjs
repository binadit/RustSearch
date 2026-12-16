// Local SIGKILL only. Keep the follower's inbox frozen until explicit delivery.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {copyFileSync,mkdirSync,mkdtempSync,readFileSync,readdirSync,renameSync,rmSync,statSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';

const [binary,...extra]=process.argv.slice(2);
assert.ok(binary && !extra.length && process.platform!=='win32','Usage: node benchmarks/publisher-loss.mjs BINARY');
const peers=new Set();
const work=mkdtempSync(join(tmpdir(),'rs-loss-'));
const out=join(work,'outbox','current.rsnap'), inbox=join(work,'inbox');
const dir=join(work,'main','index-books');
async function start(writer,live=false){
  const child=spawn(resolve(binary),['--bind','127.0.0.1:0','--data',join(work,writer?'main':live?'connected':'reader'),
    ...(writer?['--publish',join(work,'outbox')]:['--follow',live?join(work,'outbox'):inbox])],{stdio:['ignore','pipe','inherit']});
  const stopped=new Promise(r=>{
    child.once('error',()=>r({code:-1}));
    child.once('close',(code,signal)=>r({code,signal}));
  });
  const timer=setTimeout(()=>child.kill('SIGKILL'),60000);
  const peer={child,stopped};
  peers.add(peer);
  stopped.then(()=>{clearTimeout(timer); peers.delete(peer);});
  const greeting=(await createInterface({input:child.stdout})[Symbol.asyncIterator]().next()).value;
  const url=/^RustSearch listening on (http:\/\/127\.0\.0\.1:\d+)$/.exec(greeting)?.[1];
  assert.ok(url,'startup failed');
  peer.send=async(method,path,body,status=200)=>{
    const bulk=typeof body==='string';
    const response=await fetch(url+path,{method,signal:AbortSignal.timeout(15000),redirect:'error',
      headers:{'content-type':bulk?'application/x-ndjson':'application/json'},
      body:bulk?body:JSON.stringify(body)});
    assert.equal(response.status,status,method+' '+path+' returned '+response.status);
    return response.json();
  };
  return peer;
}
async function until(test){
  const end=performance.now()+15000;
  while(!await test()){
    assert.ok(performance.now()<end,'timed out waiting for '+test);
    await delay(50);
  }
}
function deliver(){
  const next=join(inbox,'next');
  copyFileSync(out,next);
  const generation=JSON.parse(readFileSync(next,'utf8').split('\n',1)[0])[0];
  renameSync(next,join(inbox,'current.rsnap'));
  return generation;
}
const rows=Array.from({length:128},(_,n)=>({stock:n,label:Array.from({length:200},(_,i)=>'product'+n+'x'+i).join(' ')}));
const ids=rows.map((_,n)=>'pending-'+n);
const bulk=rows.map((source,n)=>JSON.stringify({create:{_id:ids[n]}})+'\n'+JSON.stringify(source)+'\n').join('');
const clock=()=>JSON.parse(JSON.parse(readFileSync(join(dir,'meta.json'),'utf8')).payload).seq_no;
async function crash({child,stopped,send}){
  const before=clock(), known=new Set(readdirSync(dir));
  const pending=send('POST','/books/_bulk',bulk).then(()=>null,e=>e);
  // A nonempty new term dictionary witnesses index work, not just request delivery.
  const limit=performance.now()+10000;
  for(;;){
    assert.ok(performance.now()<limit && clock()===before,'missed pre-commit window');
    const fresh=readdirSync(dir).find(f=>f.endsWith('.term') && !known.has(f));
    if(fresh && statSync(join(dir,fresh)).size>0) break;
    await delay(1);
  }
  assert.ok(child.kill('SIGKILL'));
  assert.equal((await stopped).signal,'SIGKILL');
  assert.equal((await pending)?.name,'TypeError','expected interrupted transport');
  assert.equal(clock(),before,'missed pre-commit window');
}
async function reconcile(send,replayed){
  const keys=['a','b',...ids];
  const docs=(await send('POST','/books/_mget',{ids:keys})).docs;
  assert.equal(docs.length,2+ids.length);
  for(const [i,d] of docs.entries()){
    assert.equal(d._id,keys[i]);
    assert.equal(d.found,i===0 || (i>=2 && replayed));
    if(d.found){
      assert.equal(d._version,i===0?17:1);
      assert.deepEqual(d._source,i===0?{stock:9,label:'current'}:rows[i-2]);
    }
  }
  assert.equal((await send('GET','/books/_count')).count,replayed?129:1);
}
try {
  mkdirSync(inbox);
  const p=await start(true);
  await p.send('PUT','/books',{mappings:{properties:{stock:{type:'long'},label:{type:'text'}}}});
  const path='/books/_doc/';
  const put=(peer,id,version,source,status)=>peer.send('PUT',path+id+'?version_type=external&version='+version,source,status);
  const old={stock:1,label:'old'};
  assert.equal((await put(p,'a',8,old,201))._version,8);
  assert.equal((await put(p,'b',10,old,201))._version,10);
  await until(()=>readFileSync(out,'utf8').includes('[null,"b",'));
  const initial=deliver();
  const r=await start(false);
  const live=await start(false,true);
  async function stale(){
    const state=await r.send('GET','/_rustsearch/replication');
    assert.deepEqual(state,{role:'replica',generation:initial,error:false});
    for(const [id,version] of [['a',8],['b',10]]){
      const doc=await r.send('GET',path+id);
      assert.equal(doc._version,version);
      assert.deepEqual(doc._source,old);
    }
    await put(r,'a',99,old,403);
  }
  await stale();
  const removed=await p.send('DELETE',path+'b?version_type=external&version=16');
  assert.equal(removed.result,'deleted');
  assert.equal(removed._version,16);
  assert.equal((await put(p,'a',17,{stock:9,label:'current'},200))._version,17);
  // One reader advances while delivery to the other remains suspended.
  await until(async()=> (await live.send('GET',path+'a'))._version===17);
  await reconcile(live.send,false);
  await stale();
  await crash(p);
  await reconcile(live.send,false);
  await put(live,'a',99,old,403);
  assert.ok(live.child.kill('SIGKILL'));
  assert.equal((await live.stopped).signal,'SIGKILL');
  await stale();
  const recovered=await start(true);
  await reconcile(recovered.send,false);
  await put(recovered,'b',16,old,409);
  await put(recovered,'a',16,old,409);
  const reply=await recovered.send('POST','/books/_bulk',bulk);
  assert.equal(reply.errors,false);
  assert.deepEqual(reply.items.map(({create:c})=>[c._id,c.status,c._version]),ids.map(id=>[id,201,1]));
  await reconcile(recovered.send,true);
  await stale();
  await until(()=>readFileSync(out,'utf8').includes('[null,"pending-127",'));
  // The replay committed with one reader offline and the other stale.
  const resumed=await start(false,true);
  await reconcile(resumed.send,true);
  await put(resumed,'a',99,old,403);
  await stale();
  const latest=deliver();
  assert.notEqual(latest,initial);
  await until(async()=> (await r.send('GET','/_rustsearch/replication')).generation===latest);
  await until(async()=> (await resumed.send('GET','/_rustsearch/replication')).generation===latest);
  await reconcile(r.send,true);
  await reconcile(resumed.send,true);
  await put(r,'a',99,old,403);
  console.log('Publisher SIGKILL: stale read-only follower, recovered update v17 and delete v16, 0/128 before retry, 128/128 after retry on writer, restarted reader and delayed reader');
} finally {
  for(const peer of [...peers]){
    peer.child.kill('SIGINT');
    await peer.stopped;
  }
  rmSync(work,{force:true,recursive:true});
}
