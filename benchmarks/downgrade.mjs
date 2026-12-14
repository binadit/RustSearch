// Isolated compatibility drill. Only the two trusted executables are inputs.
import assert from 'node:assert/strict';
import {spawn,spawnSync} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {once} from 'node:events';
import {existsSync,mkdtempSync,readFileSync,rmSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';

assert.equal(process.argv.length,4,'node benchmarks/downgrade.mjs CURRENT_CLI RS1_CLI');
const [current,legacy]=process.argv.slice(2).map(file=>resolve(file));
assert.ok(existsSync(current) && existsSync(legacy));
process.umask(0o077);
const work=mkdtempSync(join(tmpdir(),'downgrade-'));
const primary=join(work,'primary'), restored=join(work,'clean'), auth=join(work,'auth');
const token=randomBytes(32).toString('hex');
let cli,base;

async function start(binary,path,options=[]) {
  cli=spawn(binary,['--data',path,'--bind','127.0.0.1:0','--auth-file',auth,...options],
    {stdio:['ignore','pipe','ignore']});
  const lines=createInterface({input:cli.stdout});
  const [line]=await once(lines,'line',{signal:AbortSignal.timeout(20000)});
  lines.close();
  assert.match(line,/^RustSearch listening on http:\/\/127\.0\.0\.1:[0-9]+$/);
  base=line.split(' ').at(-1);
}

async function stop() {
  if (cli?.pid && cli.exitCode===null && cli.signalCode===null) {
    cli.kill('SIGINT');
    try {
      const [code]=await once(cli,'close',{signal:AbortSignal.timeout(10000)});
      assert.equal(code,0);
    } finally {
      if (cli.exitCode===null && cli.signalCode===null) cli.kill('SIGKILL');
    }
  }
}

async function call(method,path,body,status=200) {
  const response=await fetch(base+path,{method,headers:{authorization:'Bearer '+token,
    'content-type':'application/json'},redirect:'error',
    body:JSON.stringify(body),signal:AbortSignal.timeout(10000)});
  assert.equal(response.status,status,method+' '+path);
  return response.json();
}

// A stopped writer starts as a publisher without taking any further writes.
async function freeze(binary,format) {
  const feed=join(work,format);
  await start(binary,primary,['--publish',feed]);
  const status=await call('GET','/_rustsearch/replication');
  assert.equal(status.error,false);
  assert.ok(status.generation.startsWith(format+'-'));
  await stop();
  return join(feed,'current.rsnap');
}

function restore(snapshot,destination,ok) {
  const result=spawnSync(legacy,['--restore',snapshot,'--data',destination],
    {timeout:30000,stdio:'ignore'});
  assert.equal(result.error,undefined);
  assert.equal(result.signal,null);
  assert.equal(result.status===0,ok);
  assert.equal(existsSync(destination),ok);
}

const row=(title,units,active)=>({title,units,active});
const fixed=row('Fixed',42,false),before=row('Before',2,true),after=row('Café\nΔ',-9007199254740991,false);
const added=row('New',0,true),reused=row('Reused',9007199254740991,true);
const initial=new Map([['a',before],['b',before],['c',fixed],['d',before]]);
const expected=new Map([['a',after],['c',fixed],['d',reused],['e',added]]);
const offset=40;
const events=[
  {seq:41,op:'put',id:'a',doc:after},
  {seq:42,op:'delete',id:'b'},
  {seq:43,op:'put',id:'e',doc:added},
  {seq:44,op:'delete',id:'d'},
  {seq:45,op:'put',id:'d',doc:reused},
];
const highWater=45;

// Synthetic fixture contract only. Validate the entire interval before writing.
async function replay(batch) {
  assert.equal(batch.length,highWater-offset,'incomplete interval');
  const ids=new Set(initial.keys());
  const plan=batch.map(({seq,op,id,doc,...extra},i)=>{
    assert.equal(seq,offset+i+1,'noncontiguous offset');
    assert.deepEqual(extra,{});
    assert.match(id,/^[a-z]$/);
    if (op==='delete') {
      assert.equal(doc,undefined);
      assert.ok(ids.delete(id));
      return ['DELETE',id,undefined,200,'deleted'];
    }
    assert.equal(op,'put','unsupported event');
    assert.deepEqual(Object.keys(doc).sort(),['active','title','units']);
    assert.ok(typeof doc.title==='string' && typeof doc.active==='boolean' && Number.isSafeInteger(doc.units));
    const present=ids.has(id);
    ids.add(id);
    return ['PUT',id,doc,present?200:201,present?'updated':'created'];
  });
  for (const [method,id,body,status,result] of plan) {
    const ack=await call(method,'/items/_doc/'+id,body,status);
    assert.equal(ack._id,id);
    assert.equal(ack.result,result);
  }
}

async function verify(rows) {
  assert.equal((await call('GET','/items/_count')).count,rows.size);
  for (const id of new Set([...initial.keys(),...expected.keys()])) {
    const doc=await call('GET','/items/_doc/'+id,undefined,rows.has(id)?200:404);
    assert.equal(doc._id,id);
    assert.equal(doc.found,rows.has(id));
    assert.deepEqual(doc._source,rows.get(id));
  }
}

try {
  writeFileSync(auth,token+' admin\n',{mode:0o600});
  const source=join(work,'events.json');
  writeFileSync(source,JSON.stringify(events),{flag:'wx',mode:0o600});
  const readEvents=()=>JSON.parse(readFileSync(source,'utf8'));
  await start(legacy,primary);
  await call('PUT','/items',{mappings:{properties:{
    title:{type:'text'},units:{type:'long'},active:{type:'boolean'},
  }}});
  for (const [id,body] of initial) await call('PUT','/items/_doc/'+id,body,201);
  await verify(initial);
  await stop();
  const checkpoint=await freeze(legacy,'rs1');

  await start(current,primary);
  await verify(initial);
  await replay(readEvents());
  await verify(expected);
  await stop();
  const recent=await freeze(current,'rs2');
  restore(recent,join(work,'reject'),false);
  restore(checkpoint,restored,true);
  await start(legacy,restored);
  await verify(initial);
  await assert.rejects(verify(expected),assert.AssertionError);
  const unsupported=readEvents();
  unsupported.at(-1).op='script';
  await assert.rejects(replay(unsupported),/unsupported event/);
  const gap=readEvents();
  gap.at(-1).seq++;
  await assert.rejects(replay(gap),/noncontiguous offset/);
  await assert.rejects(replay(readEvents().slice(0,-1)),/incomplete interval/);
  await verify(initial);
  await replay(readEvents());
  await verify(expected);
  await stop();
  await start(legacy,restored);
  await verify(expected);
  await stop();
  console.log('rs2 rejected, rs1 baseline verified, 3 invalid batches blocked, 5 acknowledged events reconciled, 4 live documents verified after legacy restart');
} finally {
  try { await stop(); } finally { rmSync(work,{recursive:true,force:true}); }
}
