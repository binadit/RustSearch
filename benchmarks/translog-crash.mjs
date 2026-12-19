// Unix. Start and SIGKILL only direct children on fresh loopback data.
// No existing server address or data directory is accepted.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {mkdtempSync, readdirSync, rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';
import {isDeepStrictEqual} from 'node:util';

const [binary,...extra]=process.argv.slice(2);
assert.ok(binary && extra.length===0 && process.platform!=='win32',
  'Usage: node benchmarks/translog-crash.mjs BINARY (Unix only)');
const deadline=performance.now()+240000;
function remaining(ms) {
  const available=Math.floor(deadline-performance.now());
  assert.ok(available>0,'overall deadline exceeded');
  return Math.min(ms,available);
}
const REPLAY='RustSearch applied one unconfirmed transaction log batch';

// Every child still alive. A failed or interrupted run must not leave one.
const children=new Set();
function reap() { for(const child of children) child.kill('SIGKILL'); }
// An error outside the main block must not leave a child either.
process.on('exit',reap);
for(const signal of ['SIGINT','SIGTERM','SIGHUP']) process.once(signal,()=>{ reap(); process.exit(1); });

async function start(root,flags=['--translog']) {
  const child=spawn(resolve(binary),['--data',root,'--bind','127.0.0.1:0',...flags],{stdio:['ignore','pipe','pipe']});
  children.add(child);
  child.once('close',()=>children.delete(child));
  const stopped=new Promise(done=>{
    child.once('error',()=>done({code:-1}));
    child.once('close',(code,signal)=>done({code,signal}));
  });
  let notes='';
  child.stderr.setEncoding('utf8').on('data',text=>{notes+=text;});
  const watchdog=setTimeout(()=>child.kill('SIGKILL'),remaining(60000));
  const lines=createInterface({input:child.stdout});
  const greeting=(await lines[Symbol.asyncIterator]().next()).value;
  const port=/^RustSearch listening on http:\/\/127\.0\.0\.1:(\d+)$/.exec(greeting??'')?.[1];
  async function send(method,path,body,expected) {
    const bulk=typeof body==='string';
    const response=await fetch('http://127.0.0.1:'+port+path,{
      method,body:body===undefined?undefined:bulk?body:JSON.stringify(body),redirect:'error',
      signal:AbortSignal.timeout(remaining(20000)),
      headers:{'content-type':bulk?'application/x-ndjson':'application/json'}
    });
    if(expected) assert.ok(expected.includes(response.status),method+' '+path+' returned '+response.status);
    return {status:response.status,body:await response.json()};
  }
  async function stop(signal) {
    clearTimeout(watchdog);
    if(child.exitCode===null && child.signalCode===null) child.kill(signal);
    const result=await stopped;
    lines.close();
    return result;
  }
  return {port,send,stop,stopped,replays:()=>notes.split(REPLAY).length-1};
}

const root=mkdtempSync(join(tmpdir(),'rustsearch-translog-'));
// Acknowledged state per index: id to source, version and revision token.
const model={grown:new Map(),fixed:new Map()};
const row=(ack,source)=>({_source:source,_version:ack._version,_seq_no:ack._seq_no,_primary_term:ack._primary_term});
let serial=0;

// Each step returns the request and how to fold an acknowledgement into the model.
function step(index,round) {
  const known=[...model[index].keys()];
  const kind=serial++%4;
  if(kind===1 && known.length) {
    const id=known[serial%known.length], source={n:serial,label:'replaced in round '+round};
    return {method:'PUT',path:'/'+index+'/_doc/'+id,body:source,ids:[id],
      accept:ack=>model[index].set(id,row(ack,source)),outcome:new Map([[id,source]])};
  }
  if(kind===2 && known.length>4) {
    const id=known[serial%known.length];
    return {method:'DELETE',path:'/'+index+'/_doc/'+id,ids:[id],
      accept:()=>model[index].delete(id),outcome:new Map([[id,null]])};
  }
  if(kind===3) {
    const rows=Array.from({length:8},(_,i)=>['bulk-'+serial+'-'+i,
      {n:serial*10+i,label:'batch '+serial,...(index==='grown'&&round%3===0?{['extra'+round]:true}:{})}]);
    return {method:'POST',path:'/'+index+'/_bulk',ids:rows.map(([id])=>id),outcome:new Map(rows),
      body:rows.map(([id,source])=>JSON.stringify({create:{_id:id}})+'\n'+JSON.stringify(source)+'\n').join(''),
      accept:reply=>{
        assert.equal(reply.errors,false);
        rows.forEach(([id,source],i)=>model[index].set(id,row(reply.items[i].create,source)));
      }};
  }
  const id='doc-'+serial, source={n:serial,label:'created in round '+round};
  return {method:'PUT',path:'/'+index+'/_doc/'+id,body:source,ids:[id],
    accept:ack=>model[index].set(id,row(ack,source)),outcome:new Map([[id,source]])};
}

async function verify(server,index,flight) {
  const ids=[...model[index].keys(),...(flight?.ids??[])].filter((id,i,all)=>all.indexOf(id)===i);
  const found=new Map();
  for(let at=0;at<ids.length;at+=200) {
    const {body}=await server.send('POST','/'+index+'/_mget',{ids:ids.slice(at,at+200)},[200]);
    for(const doc of body.docs) found.set(doc._id,doc);
  }
  // The interrupted request is atomic: every item landed or none did.
  let landed=null;
  if(flight) {
    const states=flight.ids.map(id=>{
      const want=flight.outcome.get(id), doc=found.get(id), before=model[index].get(id);
      const after=want===null?!doc.found:doc.found && isDeepStrictEqual(doc._source,want)
        && doc._version===(before?before._version+1:1);
      const unchanged=before?doc.found && doc._seq_no===before._seq_no:!doc.found;
      assert.ok(after!==unchanged,'interrupted write left a partial state for '+id);
      return after;
    });
    landed=states[0];
    assert.ok(states.every(state=>state===landed),'interrupted batch applied only in part');
    if(landed) for(const id of flight.ids) {
      const doc=found.get(id);
      if(flight.outcome.get(id)===null) model[index].delete(id);
      else model[index].set(id,row(doc,doc._source));
    }
  }
  for(const [id,want] of model[index]) {
    const doc=found.get(id);
    assert.deepEqual({_source:doc._source,_version:doc._version,_seq_no:doc._seq_no,_primary_term:doc._primary_term},
      want,'acknowledged write lost or changed for '+index+'/'+id);
  }
  const {body}=await server.send('POST','/'+index+'/_count',{},[200]);
  assert.equal(body.count,model[index].size,'unexpected live count in '+index);
  assert.deepEqual(readdirSync(join(root,'index-'+index,'translog')),['applied']);
  return landed;
}

try {
  let server=await start(root);
  assert.ok(server.port,'writer failed to start');
  await server.send('PUT','/fixed',{mappings:{properties:{n:{type:'long'},label:{type:'text'}}}},[200]);
  let first=await server.send('PUT','/grown/_doc/seed',{n:0,label:'seed'},[201]);
  model.grown.set('seed',row(first.body,{n:0,label:'seed'}));
  let latency=30, acknowledged=0, replayed=0, landed=0, lost=0, rounds=0, flight=null, target=null;
  while(rounds<40 && (rounds<10 || replayed===0 || lost===0)) {
    rounds++;
    target=rounds%2?'grown':'fixed';
    for(let i=0;i<6;i++) {
      const request=step(target,rounds), began=performance.now();
      const reply=await server.send(request.method,request.path,request.body,[200,201]);
      latency=latency*0.8+(performance.now()-began)*0.2;
      request.accept(reply.body);
      acknowledged++;
    }
    flight=step(target,rounds);
    const pending=server.send(flight.method,flight.path,flight.body).catch(()=>null);
    // Every third round stops the writer before it can log the request.
    if(rounds%3) await delay(Math.random()*latency*1.2);
    const exit=await server.stop('SIGKILL');
    const reply=await pending;
    // A response that won the race is an acknowledgement like any other.
    if(reply && reply.status<300) { flight.accept(reply.body); acknowledged++; flight=null; }
    else assert.equal(exit.signal,'SIGKILL');
    server=await start(root);
    assert.ok(server.port,'writer failed to reopen after SIGKILL in round '+rounds);
    const result=await verify(server,target,flight);
    await verify(server,target==='grown'?'fixed':'grown',null);
    const replays=server.replays();
    assert.ok(replays<=1 && (replays===0 || result===true),'unexpected replay report');
    replayed+=replays;
    if(result===true) landed++;
    if(result===false) lost++;
  }
  assert.ok(replayed>0,'no interruption fell between the log record and the index commit');
  assert.ok(lost>0,'no interruption preceded the log record');
  assert.equal((await server.stop('SIGINT')).code,0,'clean shutdown failed');
  // A clean stop leaves nothing to resolve, and the mode stays pinned.
  server=await start(root);
  assert.equal(server.replays(),0);
  await verify(server,'grown',null);
  await verify(server,'fixed',null);
  assert.equal((await server.stop('SIGINT')).code,0);
  const plain=await start(root,[]);
  assert.equal(plain.port,undefined,'an unlogged writer opened a logged catalog');
  assert.notEqual((await plain.stop('SIGKILL')).code,0);
  console.log('Transaction log survived '+rounds+' SIGKILL rounds: '+acknowledged+' acknowledged writes intact, '+
    landed+' interrupted batches landed whole ('+replayed+' applied from the log), '+lost+' never started.');
} finally {
  reap();
  rmSync(root,{recursive:true,force:true});
}
