// One synthetic append-only source, two isolated projections and a test-only router.
import assert from 'node:assert/strict';
import {fork,spawn} from 'node:child_process';
import {createHash,randomBytes,randomUUID} from 'node:crypto';
import {once} from 'node:events';
import {isDeepStrictEqual} from 'node:util';
import {appendFileSync,closeSync,fsyncSync,openSync,renameSync,mkdtempSync,readFileSync,rmSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {fileURLToPath} from 'node:url';

const [port,mode]=process.argv.slice(2);
const child=mode==='--project' && process.send && process.argv.length===4;
assert.ok((process.argv.length===3 || child) && /^[1-9]\d{0,4}$/.test(port) && Number(port)<=65535,
  'Usage: node benchmarks/cutover.mjs OPENSEARCH_PORT');
const root=fileURLToPath(new URL('../',import.meta.url));
const binary=resolve(process.env.CARGO_TARGET_DIR||join(root,'target'),'debug/rustsearch');
const job=child?(await once(process,'message'))[0]:null;
if (child) process.disconnect();
const name=job?.name??'cutover-'+randomUUID();
const source=job?.source??randomUUID();
const dir=job?.dir??mkdtempSync(join(tmpdir(),'cutover-'));
const log=join(dir,'source.ndjson'),auth=join(dir,'keys');
const secret=child?readFileSync(auth,'utf8').split(' ')[0]:randomBytes(32).toString('hex');
const old={port,role:'old'},next={role:'next'};
for (const engine of [old,next]) engine.target=randomBytes(32).toString('hex');
let cli,created=false;
const mappings={properties:{title:{type:'text'},kind:{type:'keyword'},rank:{type:'long'}}};
async function start() {
  cli=spawn(binary,['--data',join(dir,'data'),'--bind','127.0.0.1:0','--auth-file',auth],
    {stdio:['ignore','pipe','ignore']});
  const lines=createInterface({input:cli.stdout});
  const [line]=await once(lines,'line',{signal:AbortSignal.timeout(10000)});
  lines.close();
  assert.match(line,/^RustSearch listening on http:\/\/127\.0\.0\.1:[0-9]+$/);
  next.port=line.split(':').at(-1);
}
async function stop() {
  if (cli?.pid && cli.exitCode===null && cli.signalCode===null) {
    cli.kill('SIGINT');
    await once(cli,'close',{signal:AbortSignal.timeout(10000)});
  }
}
async function call(engine,method,path,body,status=200) {
  const headers={'content-type':'application/json'};
  if (engine===next) headers.authorization='Bearer '+secret;
  const response=await fetch('http://127.0.0.1:'+engine.port+'/'+name+path,{
    method,headers,body:JSON.stringify(body),redirect:'error',signal:AbortSignal.timeout(10000)});
  assert.ok([status].flat().includes(response.status),method+' '+path+' returned '+response.status);
  return response.json();
}
function events() {
  const data=readFileSync(log,'utf8');
  if (!data) return [];
  assert.ok(data.endsWith('\n'));
  return data.slice(0,-1).split('\n').map((line,i)=>{
    const row=JSON.parse(line);
    assert.equal(row.source,source,'wrong source');
    assert.equal(row.seq,i+1);
    assert.match(row.id,/^[a-z]$/);
    return row;
  });
}
function append(...items) {
  let seq=events().length;
  for (const [id,doc] of items) {
    appendFileSync(log,JSON.stringify({source,seq:++seq,id,doc})+'\n',{flush:true});
  }
}
function state() {
  const rows=new Map();
  for (const {id,doc} of events()) {
    if (doc===null) rows.delete(id);
    else rows.set(id,doc);
  }
  return rows;
}
// One writer per projection. Publish only complete, flushed records.
function persist(path,value) {
  const temp=path+'.'+randomUUID();
  writeFileSync(temp,JSON.stringify(value),{mode:0o600,flag:'wx',flush:true});
  renameSync(temp,path);
  const fd=openSync(dir,'r');
  try { fsyncSync(fd); } finally { closeSync(fd); }
}
function checkpoint(engine) { return join(dir,engine.role+'.json'); }
function record(engine,rows,offset,pending=false) {
  const covered=offset+Number(pending);
  assert.ok(Number.isSafeInteger(offset) && offset>=0 && covered<=rows.length);
  const digest=createHash('sha256').update(JSON.stringify(rows.slice(0,covered))).digest('hex');
  return {source,role:engine.role,name,target:engine.target,offset,pending,digest};
}
function load(engine,rows) {
  const saved=JSON.parse(readFileSync(checkpoint(engine),'utf8'));
  assert.ok(typeof saved.pending==='boolean');
  assert.deepEqual(saved,record(engine,rows,saved.offset,saved.pending),'checkpoint identity or history changed');
  return saved;
}
async function checkTarget(engine) {
  const result=await call(engine,'GET','/_mapping');
  assert.equal(result[name]?.mappings?._meta?.rustsearch_import_id,engine.target,'index identity changed');
}

// A pending intent can mean either side of the HTTP acknowledgement.
// Strict external writes reject newer versions. A missing GET alone is
// insufficient for a delete, so reassert that version with external_gte.
async function apply(engine,{seq,id,doc},exists,retry) {
  const path='/_doc/'+id;
  let mode='external',status=exists?200:201;
  if (retry) {
    const current=await call(engine,'GET',path,undefined,[200,404]);
    assert.equal(current._id,id);
    if (doc!==null && current.found && current._version===seq) {
      assert.deepEqual(current._source,doc);
      return;
    }
    if (doc===null && current.found===false) {
      mode='external_gte';
      status=404;
    }
  }
  const result=await call(engine,doc===null?'DELETE':'PUT',
    path+'?version='+seq+'&version_type='+mode,doc??undefined,status);
  assert.equal(result._id,id);
  assert.equal(result._version,seq);
  if (doc===null) assert.equal(result.result,status===404?'not_found':'deleted');
}
async function project(engine,crash) {
  const rows=events();
  await checkTarget(engine);
  const saved=load(engine,rows);
  for (let i=saved.offset;i<rows.length;i++) {
    const row=rows[i];
    assert.equal(row.seq,i+1);
    const retry=i===saved.offset && saved.pending;
    if (!retry) persist(checkpoint(engine),record(engine,rows,i,true));
    if (row.seq===crash?.before) process.kill(process.pid,'SIGKILL');
    const exists=rows.slice(0,i).findLast(e=>e.id===row.id)?.doc;
    await apply(engine,row,exists,retry);
    if (row.seq===crash?.after) process.kill(process.pid,'SIGKILL');
    persist(checkpoint(engine),record(engine,rows,i+1));
  }
  const reply=await call(engine,'POST','/_refresh');
  assert.equal(reply._shards.failed,0);
}
async function launch(engine,crash,mismatch) {
  const worker=fork(fileURLToPath(import.meta.url),[port,'--project'],{
    stdio:['ignore','inherit','inherit','ipc'],timeout:30000,execArgv:[]});
  const exit=once(worker,'exit');
  worker.send({dir,name,role:engine.role,port:engine.port,crash,mismatch,
    source:mismatch==='source'?randomUUID():source,
    target:mismatch==='target'?randomBytes(32).toString('hex'):engine.target});
  assert.deepEqual(await exit,crash?[null,'SIGKILL']:[0,null]);
}
async function catchUp(engine,crashes=[]) {
  for (const seq of crashes) {
    const rows=events();
    const previous=rows.slice(0,seq-1).findLast(e=>e.id===rows[seq-1].id);
    assert.ok(previous?.doc);
    await launch(engine,{before:seq});
    const intent=load(engine,rows);
    assert.deepEqual(intent,record(engine,rows,seq-1,true));
    const prior=await call(engine,'GET','/_doc/'+previous.id);
    assert.equal(prior._version,previous.seq);
    assert.deepEqual(prior._source,previous.doc);
    await launch(engine,{after:seq});
    const saved=load(engine,events());
    assert.deepEqual(saved,intent);
    const {id,doc}=events()[seq-1];
    const visible=await call(engine,'GET','/_doc/'+id,undefined,doc===null?404:200);
    assert.equal(visible.found,doc!==null);
    if (doc!==null) {
      assert.deepEqual(visible._source,doc);
      assert.equal(visible._version,seq);
    }
    if (doc===null) {
      // Run the same resume path against a different source identity and
      // an incorrect marker for the actual live index. Neither may advance.
      for (const mismatch of ['source','target']) {
        await launch(engine,undefined,mismatch);
        assert.deepEqual(load(engine,events()),saved);
      }
    }
    const changed=events();
    changed[seq-1].id='changed';
    assert.throws(()=>load(engine,changed),/history changed/);
  }
  await launch(engine);
  const saved=load(engine,events());
  assert.equal(saved.pending,false);
  assert.equal(saved.offset,events().length);
}

const queries=[
  [{match_all:{}},()=>true],
  [{term:{kind:'book'}},doc=>doc.kind==='book'],
  [{range:{rank:{gte:20,lt:50}}},doc=>doc.rank>=20 && doc.rank<50],
  [{match:{title:'blue'}},doc=>doc.title.split(' ').includes('blue')],
  [{term:{kind:'absent'}},()=>false]
];
function expected(query) {
  return [...state()].filter(([,doc])=>query[1](doc))
    .sort((a,b)=>a[1].rank-b[1].rank).map(([id,doc])=>[id,doc]);
}
async function search(engine,[query]) {
  const response=await call(engine,'POST','/_search',{query,sort:[{rank:'asc'}],size:16});
  assert.equal(response.timed_out,false);
  assert.equal(response._shards.failed,0);
  assert.equal(response.hits.total.relation,'eq');
  assert.equal(response.hits.total.value,response.hits.hits.length);
  return response.hits.hits.map(hit=>[hit._id,hit._source]);
}

// Compare indexed values independently against the source replay. The
// cursor alone cannot detect a stale search reader or an incorrect delete.
async function ready(engine) {
  await checkTarget(engine);
  const end=events().length;
  let differences=0;
  for (const query of queries) {
    if (!isDeepStrictEqual(await search(engine,query),expected(query))) differences++;
  }
  const saved=load(engine,events());
  return !saved.pending && saved.offset===end && differences===0;
}

async function route(percent) {
  assert.ok([0,10,50,100].includes(percent));
  if (percent<100 && !await ready(old)) throw new Error('OpenSearch behind');
  if (percent>0 && !await ready(next)) throw new Error('RustSearch behind');
  const counts={opensearch:0,rustsearch:0};
  for (let i=0;i<50;i++) {
    // Multiplication by 37 permutes the 50 buckets. At 10 percent the
    // five requests sent to RustSearch include all five query shapes.
    const engine=(37*i)%50<percent/2?next:old;
    const query=queries[i%queries.length];
    assert.deepEqual(await search(engine,query),expected(query));
    counts[engine===old?'opensearch':'rustsearch']++;
  }
  assert.equal(counts.rustsearch,percent/2);
  assert.equal(counts.opensearch,50-percent/2);
  console.log(JSON.stringify({seq:events().length,percent,...counts}));
}

async function verifyIDs(engine) {
  const rows=state();
  for (const id of new Set(events().map(e=>e.id))) {
    const doc=await call(engine,'GET','/_doc/'+id,undefined,rows.has(id)?200:404);
    assert.equal(doc._id,id);
    assert.equal(doc.found,rows.has(id));
    assert.deepEqual(doc._source,rows.get(id));
    if (doc.found) assert.equal(doc._version,events().findLast(e=>e.id===id).seq);
  }
  assert.ok(await ready(engine));
}

async function run() {
  writeFileSync(auth,secret+' admin\n',{mode:0o600});
  writeFileSync(log,'',{mode:0o600});
  await start();
  const schema=engine=>({...mappings,_meta:{rustsearch_import_id:engine.target}});
  await call(next,'PUT','',{mappings:schema(next)});
  await call(old,'PUT','',{settings:{number_of_shards:1,number_of_replicas:0},mappings:schema(old)});
  created=true;
  for (const engine of [old,next]) persist(checkpoint(engine),record(engine,[],0));
  append(['a',{title:'blue guide',kind:'book',rank:10}],
    ['b',{title:'green guide',kind:'book',rank:20}],
    ['c',{title:'blue pen',kind:'pen',rank:30}]);
  await catchUp(old);
  await catchUp(next);
  await verifyIDs(old);
  await verifyIDs(next);
  await route(0);
  await stop();
  assert.ok(cli.exitCode!==null || cli.signalCode!==null);
  append(['b',{title:'blue notes',kind:'book',rank:40}],['a',null],
    ['d',{title:'green folder',kind:'file',rank:50}]);
  await catchUp(old);
  await route(0);
  await start();
  assert.equal(events().length-load(next,events()).offset,3);
  assert.notDeepEqual(await search(next,queries[0]),expected(queries[0]));
  await assert.rejects(route(10),/RustSearch behind/);
  await catchUp(next,[4,5]);
  await verifyIDs(next);
  for (const percent of [10,50,100]) await route(percent);

  // The source is still authoritative. Pause the old projector after
  // cutover and refuse rollback while its visible contents are stale.
  append(['c',{title:'black pen',kind:'pen',rank:15}],['d',null],
    ['e',{title:'blue manual',kind:'book',rank:25}]);
  await catchUp(next);
  await route(100);
  await assert.rejects(retire(),/approval required/);
  assert.equal(events().length-load(old,events()).offset,3);
  assert.notDeepEqual(await search(old,queries[0]),expected(queries[0]));
  await assert.rejects(route(0),/OpenSearch behind/);
  await catchUp(old,[7,8]);
  await verifyIDs(old);
  await verifyIDs(next);
  await route(0);

  // A genuine approval can become stale even while both checkpoint
  // files still match it. Restart the writer with the same catalog.
  const approved={accepted:true,old:load(old,events()),next:load(next,events())};
  persist(approval,approved);
  await stop();
  append(['f',{title:'green guide',kind:'book',rank:60}]);
  await start();
  for (const engine of [old,next]) {
    assert.deepEqual(load(engine,events()),approved[engine.role]);
    await assert.rejects(retire(),/approval is stale/);
    if (engine===next) {
      // A decision for the latest event cannot substitute for a missing projection.
      const rows=events();
      persist(approval,{accepted:true,old:load(old,rows),next:record(next,rows,rows.length)});
      await assert.rejects(retire(),/projection is behind approval/);
      persist(approval,approved);
    }
    await checkTarget(old);
    await catchUp(engine);
  }
  await assert.rejects(retire(),/approval is stale/);
  assert.deepEqual(JSON.parse(readFileSync(approval,'utf8')),approved);
  await verifyIDs(old);
  await verifyIDs(next);
  await route(0);
  assert.deepEqual([...state().keys()],['b','c','e','f']);
  console.log('Stale approval refused after restart before, during and after catch-up');
  persist(approval,{accepted:true,old:approved.old,next:load(next,events())});
  await assert.rejects(retire(),/approval is stale/);
  persist(approval,{accepted:true,old:load(old,events()),next:load(next,events())});
  await retire();
  console.log('8 projector crashes recovered (4 before writes and 4 after responses), refused source and target mismatch, retirement approval verified');
  console.log('Verified 10 events, 400 routed reads, both stale-route refusals and rollback');
}
const approval=join(dir,'accepted.json');
async function retire() {
  let decision;
  try { decision=JSON.parse(readFileSync(approval,'utf8')); }
  catch (error) {
    if (error.code==='ENOENT') throw new Error('approval required');
    throw error;
  }
  const rows=events();
  const head={accepted:true,old:record(old,rows,rows.length),next:record(next,rows,rows.length)};
  assert.deepEqual(decision,head,'approval is stale');
  for (const engine of [old,next]) {
    assert.deepEqual(load(engine,rows),head[engine.role],'projection is behind approval');
  }
  for (const engine of [old,next]) {
    await checkTarget(engine);
    await verifyIDs(engine);
  }
  await call(old,'DELETE','');
  created=false;
}

if (child) {
  assert.ok(job.role==='next' || job.role==='old');
  assert.match(job.port,/^[1-9]\d{0,4}$/);
  const engine=job.role==='next'?next:old;
  engine.port=job.port;
  engine.target=job.target;
  if (job.mismatch) {
    await assert.rejects(project(engine),job.mismatch==='source'?/wrong source/:/index identity changed/);
  } else await project(engine,job.crash);
} else try { await run(); }
finally {
  // Failed fixture teardown is separate from simulated retirement. Never
  // remove a replacement index just because it has the same name.
  try { if (created) { await checkTarget(old); await call(old,'DELETE',''); } }
  finally {
    await stop();
    rmSync(dir,{recursive:true,force:true});
  }
}
