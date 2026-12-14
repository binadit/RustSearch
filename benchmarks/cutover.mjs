// One synthetic append-only source, two isolated projections and a test-only router.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes,randomUUID} from 'node:crypto';
import {once} from 'node:events';
import {isDeepStrictEqual} from 'node:util';
import {appendFileSync,mkdtempSync,readFileSync,rmSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {fileURLToPath} from 'node:url';

const [port]=process.argv.slice(2);
assert.ok(process.argv.length===3 && /^[1-9]\d{0,4}$/.test(port) && Number(port)<=65535,
  'Usage: node benchmarks/cutover.mjs OPENSEARCH_PORT');
const root=fileURLToPath(new URL('../',import.meta.url));
const binary=resolve(process.env.CARGO_TARGET_DIR||join(root,'target'),'debug/rustsearch');
const name='cutover-'+randomUUID();
const dir=mkdtempSync(join(tmpdir(),'cutover-'));
const log=join(dir,'source.ndjson'),auth=join(dir,'keys');
const secret=randomBytes(32).toString('hex');
const old={port,offset:0}, next={offset:0};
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
  assert.equal(response.status,status,method+' '+path);
  return response.json();
}
function events() {
  return readFileSync(log,'utf8').trimEnd().split('\n').filter(Boolean).map(line=>JSON.parse(line));
}
function append(...items) {
  let seq=events().length;
  for (const [id,doc] of items) {
    appendFileSync(log,JSON.stringify({seq:++seq,id,doc})+'\n',{flush:true});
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
async function catchUp(engine) {
  const rows=events();
  for (const {seq,id,doc} of rows.slice(engine.offset)) {
    assert.equal(seq,engine.offset+1);
    const exists=rows.slice(0,seq-1).findLast(e=>e.id===id)?.doc;
    const result=await call(engine,doc===null?'DELETE':'PUT',
      '/_doc/'+id+'?version='+seq+'&version_type=external',doc??undefined,exists?200:201);
    assert.equal(result._id,id);
    assert.equal(result._version,seq);
    engine.offset=seq;
  }
  const reply=await call(engine,'POST','/_refresh');
  assert.equal(reply._shards.failed,0);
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
  const end=events().length;
  let differences=0;
  for (const query of queries) {
    if (!isDeepStrictEqual(await search(engine,query),expected(query))) differences++;
  }
  return engine.offset===end && differences===0;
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
  await call(next,'PUT','',{mappings});
  await call(old,'PUT','',{settings:{number_of_shards:1,number_of_replicas:0},mappings});
  created=true;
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
  assert.equal(events().length-next.offset,3);
  assert.notDeepEqual(await search(next,queries[0]),expected(queries[0]));
  await assert.rejects(route(10),/RustSearch behind/);
  await catchUp(next);
  await verifyIDs(next);
  for (const percent of [10,50,100]) await route(percent);

  // The source is still authoritative. Pause the old projector after
  // cutover and refuse rollback while its visible contents are stale.
  append(['c',{title:'black pen',kind:'pen',rank:15}],['d',null],
    ['e',{title:'blue manual',kind:'book',rank:25}]);
  await catchUp(next);
  await route(100);
  assert.equal(events().length-old.offset,3);
  assert.notDeepEqual(await search(old,queries[0]),expected(queries[0]));
  await assert.rejects(route(0),/OpenSearch behind/);
  await catchUp(old);
  await verifyIDs(old);
  await verifyIDs(next);
  await route(0);

  // A fresh write after rollback must also reach both projections.
  append(['f',{title:'green guide',kind:'book',rank:60}]);
  await catchUp(old);
  await catchUp(next);
  await verifyIDs(old);
  await verifyIDs(next);
  await route(0);
  assert.deepEqual([...state().keys()],['b','c','e','f']);
  console.log('Verified 10 events, 400 routed reads, both stale-route refusals and rollback');
}
try { await run(); }
finally {
  try { if (created) await call(old,'DELETE',''); }
  finally {
    await stop();
    rmSync(dir,{recursive:true,force:true});
  }
}
