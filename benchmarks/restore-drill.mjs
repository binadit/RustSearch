// Disposable standalone writer, frozen rs2 backup and completely new destination.
import assert from 'node:assert/strict';
import {spawn,spawnSync} from 'node:child_process';
import {createHash,randomBytes} from 'node:crypto';
import {once} from 'node:events';
import {copyFileSync,existsSync,mkdirSync,mkdtempSync,realpathSync,readFileSync,rmSync,statSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';
import {fileURLToPath} from 'node:url';
import {pack,unpack,send,receive} from './restore-stream.mjs';

const root=fileURLToPath(new URL('../',import.meta.url));
const binary=resolve(process.argv[2]??join(process.env.CARGO_TARGET_DIR??join(root,'target'),'debug/rustsearch'));
const [mode,launcher]=process.argv.slice(3);
assert.ok(existsSync(binary) && (process.argv.length<=3 ||
  (mode==='--pair' && process.argv.length<=5) ||
  (mode==='--peer' && process.argv.length===4 && !process.stdin.isTTY && !process.stdout.isTTY)),
  'Supply a trusted local RustSearch binary and optional --pair [trusted launcher]');
process.umask(0o077);
const work=mkdtempSync(join(realpathSync(tmpdir()),'restore-drill-'));
const auth=join(work,'keys'),feed=join(work,'feed'),backup=join(work,'backup.rsnap');
const primary=join(work,'primary'),recovered=join(work,'recovered');
const token=randomBytes(32).toString('hex');
const digest=()=>createHash('sha256').update(readFileSync(backup)).digest('hex');
const children=new Set();

async function start(path,options=[]) {
  const cli=spawn(binary,['--data',path,'--bind','127.0.0.1:0','--auth-file',auth,...options],
    {stdio:['ignore','pipe','ignore']});
  children.add(cli);
  const lines=createInterface({input:cli.stdout});
  const [line]=await once(lines,'line',{signal:AbortSignal.timeout(20000)});
  lines.close();
  assert.match(line,/^RustSearch listening on http:\/\/127\.0\.0\.1:[0-9]+$/);
  return request.bind(null,line.split(' ').at(-1));
}

async function stop() {
  await Promise.all([...children].map(stopChild));
  children.clear();
}

async function stopChild(cli) {
  if (cli?.pid && cli.exitCode===null && cli.signalCode===null) {
    cli.kill('SIGINT');
    await once(cli,'close',{signal:AbortSignal.timeout(10000)});
  }
}

async function request(base,method,path,body,status=200) {
  const bulk=typeof body==='string';
  const response=await fetch(base+path,{method,headers:{authorization:'Bearer '+token,
    'content-type':bulk?'application/x-ndjson':'application/json'},redirect:'error',
    body:bulk?body:JSON.stringify(body),signal:AbortSignal.timeout(15000)});
  assert.equal(response.status,status,method+' '+path);
  return response.json();
}

function restore(snapshot,destination,ok) {
  const result=spawnSync(binary,['--data',destination,'--restore',snapshot],{
    timeout:60000,stdio:'ignore'});
  assert.equal(result.error,undefined);
  assert.equal(result.signal,null);
  assert.equal(result.status===0,ok);
}

const total=1000;
const checkpoint=new Map(Array.from({length:total},(_,i)=>
  [String(i),{title:'Synthetic café '+i,units:i,active:i%3===0}]));
const change={title:'Updated after snapshot',units:7001,active:true};
const insert={title:'Inserted after snapshot',units:7002,active:false};
const latest=new Map(checkpoint);
latest.set('0',change);
latest.delete('1');
latest.set('new',insert);

function guard(doc) {
  assert.ok(Number.isSafeInteger(doc._seq_no) && Number.isSafeInteger(doc._primary_term));
  return '?if_seq_no='+doc._seq_no+'&if_primary_term='+doc._primary_term;
}

async function verify(rows,read) {
  const match=await read('POST','/items/_search',{query:{match:{title:'Synthetic'}},size:0});
  assert.equal(match.hits.total.value,[...rows.values()].filter(row=>row.title.startsWith('Synthetic')).length);
  assert.equal((await read('GET','/items/_count')).count,rows.size);
  const keys=[...checkpoint.keys(),'new'];
  for (let offset=0;offset<keys.length;offset+=128) {
    const ids=keys.slice(offset,offset+128);
    const {docs}=await read('POST','/items/_mget',{ids});
    assert.equal(docs.length,ids.length);
    for (const [i,id] of ids.entries()) {
      assert.equal(docs[i]._id,id);
      if (id==='2') assert.equal(docs[i]._version,88);
      assert.equal(docs[i]._index,'items');
      assert.equal(docs[i].found,rows.has(id));
      assert.deepEqual(docs[i]._source,rows.get(id));
    }
  }
}

async function seed() {
  let call=await start(primary);
  await call('PUT','/items',{mappings:{properties:{title:{type:'text'},units:{type:'long'},active:{type:'boolean'}}}});
  const pairs=[...checkpoint].map(([id,doc])=>JSON.stringify({index:{_id:id,...(id==='2'?{version:88,version_type:'external'}:{})}})+'\n'+JSON.stringify(doc)+'\n');
  for (let i=0;i<pairs.length;i+=250) {
    const result=await call('POST','/items/_bulk',pairs.slice(i,i+250).join(''));
    assert.equal(result.errors,false);
    assert.equal(result.items.length,250);
  }
  await stop();
  // Startup publishes the entire committed catalog before the CLI is ready.
  call=await start(primary,['--publish',feed]);
  const status=await call('GET','/_rustsearch/replication');
  assert.equal(status.role,'primary');
  assert.equal(status.error,false);
  assert.match(status.generation,/^rs2-/);
  await verify(checkpoint,call);
  const before=await call('GET','/items/_doc/0');
  copyFileSync(join(feed,'current.rsnap'),backup);
  const frozen=performance.now();
  const original=digest();
  await call('PUT','/items/_doc/0',change);
  await call('DELETE','/items/_doc/1');
  await call('PUT','/items/_create/new',insert,201);
  const lastAck=performance.now();
  await verify(latest,call);
  await stop();
  assert.equal(digest(),original);

  return {before,original,freeze_to_last_ack_ms:ms(lastAck-frozen)};
}

const ms=value=>Number(value.toFixed(1));
const outbox=join(work,'restored-feed');
async function recover({before,original,freeze_to_last_ack_ms}){
  assert.equal(digest(),original);
  assert.ok(!existsSync(recovered));
  const started=performance.now();
  restore(backup,recovered,true);
  const restored=performance.now();
  let call=await start(recovered);
  // Same total as the latest state. Check every ID and source before replay.
  await verify(checkpoint,call);
  const verified=performance.now();
  const fresh=await call('GET','/items/_doc/0');
  assert.equal(fresh._version,before._version);
  assert.notEqual(fresh._primary_term,before._primary_term);
  await call('PUT','/items/_doc/0'+guard(before),change,409);
  const updated=await call('PUT','/items/_doc/0'+guard(fresh),change);
  assert.equal(updated._version,before._version+1);
  const guarded=performance.now();
  await call('PUT','/items/_doc/0'+guard(fresh),change,409);
  const remove=await call('GET','/items/_doc/1');
  await call('DELETE','/items/_doc/1'+guard(remove));
  await call('PUT','/items/_create/new',insert,201);
  await verify(latest,call);
  const reconciled=performance.now();
  await stop();

  // An existing destination and a valid-JSON source edit with a stale CRC
  // must both fail, without overwriting the reconciled copy or publishing a new one.
  restore(backup,recovered,false);
  const damaged=join(work,'damaged.rsnap'),rejected=join(work,'rejected');
  const bytes=readFileSync(backup);
  const offset=bytes.indexOf('Synthetic');
  assert.ok(offset>=0);
  bytes[offset]^=32;
  writeFileSync(damaged,bytes);
  restore(damaged,rejected,false);
  assert.ok(!existsSync(rejected));
  assert.equal(digest(),original);
  const readerTimings=[];
  const replicas=[join(work,'reader-a'),join(work,'reader-b')];
  let restarts=0,refusals=0;
  for (let pass=0;pass<2;pass++) {
    if (pass) await stop();
    const publishing=performance.now();
    call=await start(recovered,[mode==='--peer'?'--publish-bound':'--publish',outbox]);
    // Even a refused PUT can schedule a fresh generation. Keep the peer's
    // published feed quiescent for the entire return transfer.
    if(mode!=='--peer')await call('PUT','/items/_doc/0'+guard(fresh),change,409);
    const publisher=await call('GET','/_rustsearch/replication');
    assert.equal(publisher.role,'primary');
    assert.equal(publisher.error,false);
    assert.match(publisher.generation,/^rs2-/);
    const readers=[];
    for (const path of replicas) {
      assert.equal(existsSync(path),pass===1);
      readers.push(await start(path,['--follow',outbox]));
    }
    for (const read of readers) {
      // The refused PUT can publish another generation while the readers start.
      // They must reach the one the publisher has now.
      const end=performance.now()+20000;
      for(;;){
        const replica=await read('GET','/_rustsearch/replication');
        assert.equal(replica.role,'replica');
        assert.equal(replica.error,false);
        const {generation}=await call('GET','/_rustsearch/replication');
        if(replica.generation===generation)break;
        assert.ok(mode!=='--peer'&&performance.now()<end,`replica at ${replica.generation}, publisher at ${generation}`);
        await delay(100);
      }
      await read('DELETE','/items/_doc/0',undefined,403);
      refusals++;
      await verify(latest,read);
      if (pass) restarts++;
    }
    await verify(latest,call);
    readerTimings.push(performance.now()-publishing);
  }
  return {
    snapshot_bytes:statSync(backup).size,restored_documents:checkpoint.size,
    later_writes_absent:{replacement:1,deletion:1,insertion:1},
    freeze_to_last_ack_ms,
    restore_ms:ms(restored-started),verified_ms:ms(verified-started),
    guarded_write_ms:ms(guarded-started),reconciled_ms:ms(reconciled-started),
    publish_and_verify_ms:ms(readerTimings[0]),restart_and_verify_ms:ms(readerTimings[1]),
    replicas_verified:replicas.length,replica_restarts:restarts,replica_write_refusals:refusals,
    unreconciled_after_restart:0,call
  };
}

const operations=[['0',change],['1',null],['new',insert]];
async function peer(){
  const packet=await receive(process.stdin);
  assert.deepEqual(packet.operations,operations);
  assert.equal(unpack(work,backup,packet.snapshot),packet.original);
  const {call,...metrics}=await recover(packet);
  const status=await call('GET','/_rustsearch/replication');
  await send(process.stdout,{metrics,generation:status.generation,
    snapshot:pack(work,join(outbox,'current.rsnap'))});
  const ack=await receive(process.stdin);
  assert.equal(ack.verified,status.generation);
  const current=await call('GET','/_rustsearch/replication');
  assert.equal(current.error,false);
  assert.equal(current.role,'primary');
  assert.equal(current.generation,status.generation);
  await verify(latest,call);
}

async function pair(seedData){
  const started=performance.now();
  const cmd=launcher?[resolve(launcher)]:[process.execPath,fileURLToPath(import.meta.url),binary,'--peer'];
  const proc=spawn(cmd[0],cmd.slice(1),{stdio:['pipe','pipe','ignore'],timeout:180000});
  const closed=new Promise(done=>{
    proc.once('error',()=>done([1,null]));
    proc.once('close',(code,signal)=>done([code,signal]));
  });
  // A failed transport can close its input while the first frame is in flight.
  proc.stdin.on('error',()=>proc.kill());
  try{
    await send(proc.stdin,{...seedData,operations,snapshot:pack(work,backup)});
    const {snapshot,metrics,generation}=await receive(proc.stdout);
    assert.match(generation,/^rs2-[a-zA-Z0-9]{20}$/);
    assert.equal(metrics.restored_documents,total);
    assert.deepEqual(metrics.later_writes_absent,{replacement:1,deletion:1,insertion:1});
    assert.equal(metrics.replica_restarts,2);
    assert.equal(metrics.replica_write_refusals,4);
    assert.equal(metrics.unreconciled_after_restart,0);
    assert.equal(metrics.replicas_verified,2);
    mkdirSync(outbox);
    const returned=unpack(work,join(outbox,'current.rsnap'),snapshot);
    const follower=join(work,'fresh-reader');
    assert.ok(!existsSync(follower));
    for(let i=0;i<2;i++){
      const read=await start(follower,['--follow',outbox]);
      const replica=await read('GET','/_rustsearch/replication');
      assert.equal(replica.role,'replica');
      assert.equal(replica.generation,generation);
      assert.equal(replica.error,false);
      await read('DELETE','/items/_doc/0',undefined,403);
      await verify(latest,read);
      if(!i)await stop();
    }
    await send(proc.stdin,{verified:generation});
    proc.stdin.end();
    assert.deepEqual(await closed,[0,null]);
    console.log(JSON.stringify({mode:launcher?'launcher':'local-pipe',...metrics,
      original_sha256:seedData.original,returned_sha256:returned,return_reader_checks:2,
      round_trip_ms:ms(performance.now()-started)}));
  }finally{
    if(proc.exitCode===null && proc.signalCode===null)proc.kill();
  }
}

try{
  writeFileSync(auth,token+' admin\n',{mode:0o600});
  if(mode==='--peer')await peer();
  else if(mode==='--pair')await pair(await seed());
  else {
    const {call,...report}=await recover(await seed());
    console.log(JSON.stringify(report));
  }
}catch(error){
  // All data is synthetic. Only the token must not be shown.
  process.stderr.write(`Recovery drill failed. ${String(error?.stack??error).replaceAll(token,'TOKEN').slice(0,2000)}\n`);
  process.exitCode=1;
}
finally {
  await stop();
  rmSync(work,{recursive:true,force:true});
}
