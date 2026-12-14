// Unix. Start and signal only direct children on fresh loopback data.
// No existing server address or data directory is accepted.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {mkdtempSync, readFileSync, readdirSync, rmSync, statSync} from 'node:fs';
import {request} from 'node:http';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';

const [binary,option,...extra]=process.argv.slice(2);
assert.ok(binary && !extra.length && (option===undefined || option==='--kill') && process.platform!=='win32',
  'Usage: node benchmarks/commit-crash.mjs BINARY [--kill] (Unix only)');
const deadline=performance.now()+90000;
function remaining(ms) {
  const available=Math.floor(deadline-performance.now());
  assert.ok(available>0,'overall deadline exceeded');
  return Math.min(ms,available);
}

async function start(root,run) {
  const lifetime=remaining(30000);
  const child=spawn(resolve(binary),['--data',root,'--bind','127.0.0.1:0'],{stdio:['ignore','pipe','inherit']});
  const stopped=new Promise(resolve=>{
    child.once('error',()=>resolve({code:-1}));
    child.once('close',(code,signal)=>resolve({code,signal}));
  });
  const reader=createInterface({input:child.stdout});
  const watchdog=setTimeout(()=>child.kill('SIGKILL'),lifetime);
  try {
    const greeting=(await reader[Symbol.asyncIterator]().next()).value;
    const port=/^RustSearch listening on http:\/\/127\.0\.0\.1:(\d+)$/.exec(greeting)?.[1];
    assert.ok(port,'local writer failed to start or reopen');
    async function send(method,path,body,status=200) {
      const bulk=typeof body==='string';
      const response=await fetch('http://127.0.0.1:'+port+'/trial'+path,{
        method,body:bulk?body:JSON.stringify(body),redirect:'error',signal:AbortSignal.timeout(remaining(10000)),
        headers:{'content-type':bulk?'application/x-ndjson':'application/json'}
      });
      assert.equal(response.status,status,method+' '+path+' returned '+response.status);
      return response.json();
    }
    await run({send,port,child,stopped});
    if(child.exitCode===null && child.signalCode===null) {
      assert.ok(child.kill('SIGINT'));
      assert.equal((await stopped).code,0,'clean shutdown failed');
    }
  } finally {
    clearTimeout(watchdog);
    reader.close();
    if(child.exitCode===null && child.signalCode===null) child.kill('SIGKILL');
    await stopped;
  }
}

const action=(op,id,source)=>JSON.stringify({[op]:{_id:id}})+'\n'+(source?JSON.stringify(source)+'\n':'');
const batch=Array.from({length:128},(_,n)=>['pending-'+n,{
  n,label:Array.from({length:200},(_,i)=>'product'+n+'x'+i).join(' ')
}]);
const body=batch.map(([id,source])=>action('create',id,source)).join('');
const original={n:1,label:'original'},updated={n:2,label:'replacement'};
const token=row=>'?if_seq_no='+row._seq_no+'&if_primary_term='+row._primary_term;
const revision=({_seq_no,_primary_term,_version})=>({_seq_no,_primary_term,_version});

async function seed(send) {
  const mapping={mappings:{properties:{label:{type:'text'},n:{type:'long'}}}};
  assert.equal((await send('PUT','',mapping)).acknowledged,true);
  const old=await send('PUT','/_doc/main',original,201);
  const main=await send('PUT','/_doc/main'+token(old),updated);
  assert.equal(main._version,2);
  await send('PUT','/_doc/main'+token(old),original,409);
  const initialDelete=await send('PUT','/_doc/deleted',original,201);
  assert.equal(initialDelete._version,1);
  const staged=Array.from({length:16},(_,n)=>['ack-'+n,{n,label:'stable '+n}]);
  const mixed=action('create','main',original)+action('index','bad',{n:'oops'})+
    action('delete','deleted')+staged.map(([id,source])=>action('create',id,source)).join('');
  const reply=await send('POST','/_bulk',mixed);
  assert.equal(reply.errors,true);
  assert.deepEqual(reply.items.map(item=>Object.values(item)[0].status),[409,400,200,...staged.map(()=>201)]);
  assert.equal(reply.items[0].create._id,'main');
  assert.equal(reply.items[1].index._id,'bad');
  assert.equal(reply.items[2].delete._id,'deleted');
  assert.equal(reply.items[2].delete._version,2);
  assert.equal(reply.items[2].delete.result,'deleted');
  const expected=new Map([['main',{...revision(main),_source:updated}]]);
  for(const [i,[id,source]] of staged.entries()) {
    const ack=reply.items[i+3].create;
    assert.equal(ack._id,id);
    assert.ok(Number.isSafeInteger(ack._seq_no) && Number.isSafeInteger(ack._primary_term));
    expected.set(id,{...revision(ack),_source:source});
  }
  return {old,main,expected};
}

async function verify(send,expected) {
  const ids=['main','bad','deleted',...Array.from({length:16},(_,n)=>'ack-'+n),...batch.map(([id])=>id)];
  const {docs}=await send('POST','/_mget',{ids});
  assert.equal(docs.length,ids.length);
  for(const [i,id] of ids.entries()) {
    const want=expected.get(id);
    const row={_index:'trial',_id:id,found:!!want,...want};
    assert.deepEqual(docs[i],row,'wrong source, visibility or revision for '+id);
  }
  assert.equal((await send('POST','/_count',{})).count,expected.size);
  assert.equal((await send('POST','/_count',{query:{match:{label:'stable'}}})).count,16);
}

const clock=dir=>JSON.parse(JSON.parse(readFileSync(join(dir,'meta.json'),'utf8')).payload);
async function interrupt(server,dir,before,phase) {
  const {child,port,stopped}=server;
  const known=new Set(readdirSync(dir));
  const pending=request({host:'127.0.0.1',port,path:'/trial/_bulk',method:'POST',agent:false,
    signal:AbortSignal.timeout(remaining(15000)),headers:{'content-type':'application/x-ndjson','content-length':Buffer.byteLength(body)}});
  let response=false;
  pending.on('response',res=>{response=true;res.pause();});
  const sent=new Promise((resolve,reject)=>{
    pending.on('error',reject);
    pending.end(body,resolve);
  });
  const missed='Missed '+phase+' publication boundary. Rerun --kill on an idle local machine.';
  try {
    await sent;
    let segment;
    const limit=performance.now()+remaining(10000);
    while(true) {
      const current=clock(dir);
      if(phase==='before') {
        assert.equal(current.seq_no,before.seq_no,missed);
        const fresh=readdirSync(dir).find(file=>file.endsWith('.term')&&!known.has(file));
        if(fresh && statSync(join(dir,fresh)).size>0) { segment=fresh; break; }
      } else if(current.seq_no!==before.seq_no) break;
      assert.ok(performance.now()<limit && !response,missed);
      await delay(1);
    }
    assert.ok(child.kill('SIGKILL'),missed);
    assert.equal((await stopped).signal,'SIGKILL');
    if(segment) assert.ok(statSync(join(dir,segment)).size>0,missed);
    assert.equal(clock(dir).seq_no,before.seq_no+(phase==='after'?batch.length:0),missed);
  } finally {
    pending.destroy();
  }
}

async function trial(phase) {
  const root=mkdtempSync(join(tmpdir(),'rustsearch-commit-'));
  const dir=join(root,'index-trial');
  try {
    let ledger,before;
    await start(root,async server=>{
      ledger=await seed(server.send);
      await verify(server.send,ledger.expected);
      before=clock(dir);
      assert.equal(before.primary_term,ledger.main._primary_term);
      if(phase==='control') {
        const reply=await server.send('POST','/_bulk',body);
        assert.equal(reply.errors,false);
        assert.equal(reply.items.length,batch.length);
        for(const [i,{create}] of reply.items.entries()) {
          assert.equal(create.status,201);
          assert.equal(create._id,batch[i][0]);
          assert.equal(create._seq_no,before.seq_no+i);
        }
      } else await interrupt(server,dir,before,phase);
    });
    const {old,main,expected}=ledger;
    if(phase!=='before') for(const [i,[id,source]] of batch.entries()) {
      expected.set(id,{_source:source,_version:1,_primary_term:before.primary_term,_seq_no:before.seq_no+i});
    }
    const next=before.seq_no+(phase==='before'?0:batch.length);
    await start(root,async ({send})=>{
      await verify(send,expected);
      await send('PUT','/_doc/main'+token(old),original,409);
      const ack=await send('PUT','/_doc/main'+token(main),{n:3,label:'recovered'});
      assert.equal(ack._seq_no,next);
      assert.equal(ack._primary_term,before.primary_term);
      assert.equal(ack._version,3);
      expected.set('main',{...revision(ack),_source:{n:3,label:'recovered'}});
    });
    await start(root,({send})=>verify(send,expected));
    console.log(phase, 'publication: verified all acknowledged changes,',expected.size-17,'batch rows, and subsequent guarded write');
  } finally {
    rmSync(root,{recursive:true,force:true});
  }
}

for(const phase of option?['before','after']:['control']) await trial(phase);
