// Transfer snapshots between private local processes, without publisher sidecars.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {existsSync,mkdirSync,mkdtempSync,readFileSync,renameSync,rmSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';
import {crc32} from 'node:zlib';

const [binary,...extra]=process.argv.slice(2);
assert.ok(binary && !extra.length,'Usage: node benchmarks/identified-feed.mjs BINARY');
const root=mkdtempSync(join(tmpdir(),'identified-feed-'));
const inbox=join(root,'inbox'), path=join(inbox,'current.rsnap');
const marker=name=>join(root,name,'.follower.json');
const peers=new Set();

async function start(name,args,refused=false){
  const child=spawn(resolve(binary),['--bind','127.0.0.1:0','--data',join(root,name),...args],
    {stdio:['ignore','pipe','ignore'],timeout:60000,killSignal:'SIGKILL'});
  const stopped=new Promise(done=>{
    child.once('error',()=>done({code:null}));
    child.once('close',(code,signal)=>done({code,signal}));
  });
  const peer={child,stopped};
  peers.add(peer);
  stopped.then(()=>peers.delete(peer));
  const lines=createInterface({input:child.stdout});
  const greeting=await lines[Symbol.asyncIterator]().next();
  lines.close();
  if(refused){
    assert.ok(greeting.done,'refused process announced readiness');
    const {code,signal}=await stopped;
    assert.ok(code===1 && !signal,'expected a controlled refusal');
    return;
  }
  const base=/^RustSearch listening on (http:\/\/127\.0\.0\.1:\d+)$/.exec(greeting.value)?.[1];
  assert.ok(base,'failed to start '+name);
  peer.call=async(method,route,body,status=200)=>{
    const res=await fetch(base+route,{method,signal:AbortSignal.timeout(5000),redirect:'error',
      headers:{'content-type':'application/json'},body:JSON.stringify(body)});
    assert.equal(res.status,status,method+' '+route);
    return res.json();
  };
  return peer;
}
async function stop({child,stopped}){
  assert.ok(child.kill('SIGINT'));
  assert.equal((await stopped).code,0);
}
async function until(sample){
  const end=performance.now()+15000;
  for(;;){
    const value=await sample();
    if(value)return value;
    assert.ok(performance.now()<end,'timed out waiting for replication');
    await delay(50);
  }
}
function snapshot(feed,id,stock){
  return until(()=>{
    const text=readFileSync(join(feed,'current.rsnap'),'utf8');
    const [generation,owner]=JSON.parse(text.split('\n',1)[0]);
    assert.match(generation,/^rs3-[A-Za-z0-9]{20}$/);
    assert.equal(owner,id);
    return text.includes('"stock":'+stock+'}') && {text,generation};
  });
}
function deliver(text){
  writeFileSync(path+'.next',text);
  renameSync(path+'.next',path);
}
const follow=id=>['--follow',inbox,'--expect-publisher',id];
async function status(reader,generation,error){
  await until(async()=>{
    const s=await reader.call('GET','/_rustsearch/replication');
    assert.equal(s.role,'replica');
    return s.generation===generation && s.error===error;
  });
}
const doc='/books/_doc/';
async function previous(reader){
  const item=await reader.call('GET',doc+'a');
  assert.equal(item._version,8);
  assert.deepEqual(item._source,{stock:1});
  assert.equal((await reader.call('GET',doc+'b'))._source.stock,2);
  await reader.call('PUT',doc+'a',{stock:0},403);
}

try{
  mkdirSync(inbox);
  const aFeed=join(root,'a-feed'),bFeed=join(root,'b-feed');
  const a=await start('alpha',['--publish-identified',aFeed]);
  const b=await start('beta',['--publish-identified',bFeed]);
  const aId=readFileSync(join(aFeed,'.publisher-id'),'utf8');
  const bId=readFileSync(join(bFeed,'.publisher-id'),'utf8');
  for(const id of [aId,bId])assert.match(id,/^[a-f0-9]{32}$/);
  assert.notEqual(aId,bId);
  await a.call('PUT',doc+'b',{stock:2},201);
  await a.call('PUT',doc+'a?version_type=external&version=8',{stock:1},201);
  await b.call('PUT',doc+'a',{stock:99},201);
  const first=await snapshot(aFeed,aId,1);
  const other=await snapshot(bFeed,bId,99);
  await stop(b);
  await start('beta',['--publish-bound',bFeed],true);
  assert.equal(readFileSync(join(bFeed,'current.rsnap'),'utf8'),other.text);
  await stop(await start('beta',['--publish-identified',bFeed]));
  const boundFeed=join(root,'bound-feed');
  await stop(await start('bound',['--publish-bound',boundFeed]));
  await start('bound',['--publish-identified',boundFeed],true);
  deliver(first.text);
  await start('bad-id',follow('A'.repeat(32)),true);
  await start('missing-feed',['--expect-publisher',aId],true);
  await start('legacy',['--follow',inbox],true);
  await start('wrong',follow(bId),true);
  assert.ok(!existsSync(marker('wrong')));
  const reader=await start('reader',follow(aId));
  const binding=readFileSync(marker('reader'),'utf8');
  assert.equal(JSON.parse(binding).version,2);
  assert.ok(binding.includes(aId));
  await status(reader,first.generation,false);
  await previous(reader);

  // The generation shortcut must still validate identity. Keep a valid CRC.
  const lines=other.text.trimEnd().split('\n');
  lines[0]=JSON.stringify([first.generation,bId]);
  const records=lines.slice(0,-1).join('\n')+'\n';
  deliver(records+crc32(records)+'\n');
  await status(reader,first.generation,true);
  await previous(reader);
  deliver(first.text);
  await status(reader,first.generation,false);
  renameSync(path,join(root,'held'));
  await status(reader,first.generation,true);
  await previous(reader);
  deliver(first.text);
  await status(reader,first.generation,false);
  deliver(other.text);
  await status(reader,first.generation,true);
  await previous(reader);
  await stop(reader);

  await start('reader',follow(aId),true);
  await start('reader',follow(bId),true);
  const oldFeed=join(root,'old-feed');
  const old=await start('legacy-writer',['--publish',oldFeed]);
  const legacy=readFileSync(join(oldFeed,'current.rsnap'),'utf8');
  await stop(old);
  deliver(legacy);
  await start('reader',['--follow',inbox],true);
  await start('reader',follow(aId),true);
  assert.equal(readFileSync(marker('reader'),'utf8'),binding);

  deliver(first.text);
  const restarted=await start('reader',follow(aId));
  await previous(restarted);
  await a.call('DELETE',doc+'b');
  await a.call('PUT',doc+'a?version_type=external&version=17',{stock:9});
  const latest=await snapshot(aFeed,aId,9);
  deliver(latest.text);
  await status(restarted,latest.generation,false);
  const updated=await restarted.call('GET',doc+'a');
  assert.equal(updated._version,17);
  assert.deepEqual(updated._source,{stock:9});
  await restarted.call('GET',doc+'b',undefined,404);
  assert.equal((await restarted.call('GET','/books/_count')).count,1);
  assert.equal(readFileSync(marker('reader'),'utf8'),binding);
  console.log('Identified feed passed: two publishers, wrong and missing deliveries, pinned restart, downgrade refusal, update and delete.');
}finally{
  for(const peer of [...peers]){
    peer.child.kill('SIGTERM');
    await peer.stopped;
  }
  rmSync(root,{recursive:true,force:true});
}
