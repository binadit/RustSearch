// Optional local-only integration. No supplied database, service or credentials.
import assert from 'node:assert/strict';
import {spawn,spawnSync} from 'node:child_process';
import {randomBytes,randomUUID} from 'node:crypto';
import {once} from 'node:events';
import {mkdtempSync,readFileSync,writeFileSync,rmSync,existsSync} from 'node:fs';
import {createServer} from 'node:http';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';
import {fileURLToPath} from 'node:url';

assert.ok(process.argv.length===2 || (process.argv.length===3 && ['--expiry','--snapshot'].includes(process.argv[2])));
assert.notEqual(process.getuid(),0);
const root=fileURLToPath(new URL('../',import.meta.url));
const dir=mkdtempSync('/tmp/rs-outbox-'), db=join(dir,'pg');
const token=randomBytes(32).toString('hex');
const env={LC_ALL:'C',PATH:process.env.PATH,HOME:dir,PGUSER:'fixture',PGCLIENTENCODING:'UTF8'};
const psql=['-X','-w','-qAt','-v','ON_ERROR_STOP=1','-h',dir,'-p','5432','-d','postgres'];
const peers=new Set();
let rust, port, hold, fault, writes=0, retriedDelete=false;
function execute(program,args,input) {
  const cmd=spawnSync(program,args,{env,input,encoding:'utf8',timeout:30000});
  assert.equal(cmd.status,0,program+' failed');
  return cmd.stdout.trim();
}
const sql=input=>execute('psql',psql,input);
function child(program,args,settings=env) {
  const proc=spawn(program,args,{env:settings,stdio:['pipe','pipe','pipe']});
  peers.add(proc);
  proc.once('close',()=>peers.delete(proc));
  return proc;
}
async function waitLine(proc,pattern) {
  const lines=createInterface({input:proc.stdout});
  const [line]=await once(lines,'line',{signal:AbortSignal.timeout(10000)});
  lines.close();
  assert.match(line,pattern);
  return line;
}
async function request(path,method='GET',body,headers={}) {
  const response=await fetch('http://127.0.0.1:'+port+path,{
    method,body,redirect:'error',signal:AbortSignal.timeout(10000),
    headers:{...headers,authorization:'Bearer '+token}
  });
  return {status:response.status,text:await response.text()};
}
const relay=createServer(async(req,res)=>{
  try {
    assert.equal(req.headers.authorization,'Bearer '+token);
    assert.ok(['/feed','/feed/_mapping','/feed/_bulk'].includes(req.url));
    const data=[];
    for await(const part of req) data.push(part);
    const headers={};
    for (const key of ['content-type','x-rustsearch-import-id']) if (req.headers[key]) headers[key]=req.headers[key];
    let body=data.length?Buffer.concat(data):undefined;
    if(req.url==='/feed/_bulk' && fault==='partial') {
      // Inject one invalid document into a real two-item bulk request.
      const lines=body.toString().split('\n');
      lines[3]='{"amount":"invalid"}';
      body=lines.join('\n');
      fault=null;
    }
    const reply=await request(req.url,req.method,body,headers);
    if(req.url==='/feed/_bulk') {
      writes++;
      const items=JSON.parse(reply.text).items;
      if(items?.some(item=>item.delete?.status===404 && item.delete.result==='not_found')) retriedDelete=true;
      if(fault==='bad-version') {
        const batch=JSON.parse(reply.text);
        batch.items[0].delete._version=77;
        reply.text=JSON.stringify(batch);
        fault=null;
      }
      if(hold) {
        const notify=hold;
        hold=null;
        notify();
        return;
      }
    }
    res.writeHead(reply.status,{'content-type':'application/json'}).end(reply.text);
  }catch{res.destroy();}
});
function launch(follow=false){
  const args=[join(root,'tools/postgres-outbox.mjs'),dir,'5432','postgres',String(relay.address().port),'feed'];
  if(follow) args.push('--follow');
  const proc=child(process.execPath,args,{...env,RUSTSEARCH_TOKEN:token});
  let text='';
  for(const stream of [proc.stdout,proc.stderr]) stream.on('data',data=>{text+=data;});
  const done=once(proc,'close').then(([code,signal])=>{
    assert.ok(!text.includes('PRIVATE-DATA') && !text.includes(token),'sensitive log');
    return {code,signal,text};
  });
  return {proc,done};
}
async function run(expected=0) {
  const {code,text}=await launch().done;
  assert.equal(code,expected,text);
}
async function crash() {
  const committed=new Promise(resolve=>{hold=resolve;});
  const {proc,done}=launch();
  await Promise.race([committed,done.then(()=>{throw Error('worker exited before commit');})]);
  await run(1); // The first worker still owns the PostgreSQL advisory lock.
  proc.kill('SIGKILL');
  assert.equal((await done).signal,'SIGKILL');
  await until(async()=>sql('SELECT count(*) FROM pg_locks WHERE locktype=\'advisory\'')==='0');
}
async function until(test) {
  for(let i=0;i<100;i++){ if(await test())return; await delay(50); }
  throw Error('timed out waiting for fixture state');
}
const ack=()=>sql("SELECT acknowledged FROM rs_feed.clock WHERE sku='000042'");
async function liveProbe() {
  const late=child('psql',psql);
  late.stdin.write("BEGIN; INSERT INTO rs_feed.products VALUES ('late','hidden',0,false); SELECT 'staged';\n");
  await waitLine(late,/^staged$/);
  sql("BEGIN; INSERT INTO rs_feed.products VALUES('rollback',NULL,0,true); ROLLBACK;");
  sql("INSERT INTO rs_feed.products VALUES('000042','PRIVATE-DATA Café'||chr(10)||chr(34)||chr(92),9007199254740993,true)");
  await crash();
  assert.equal(ack(),'0');
  assert.ok(/"amount":9007199254740993/.test((await request('/feed/_doc/000042')).text));
  await run();
  assert.equal(ack(),'1');
  assert.equal((await request('/feed/_doc/late')).status,404);
  const closed=once(late,'close');
  late.stdin.end('COMMIT;\n');
  assert.equal((await closed)[0],0);
  await run();
  assert.equal((await request('/feed/_doc/late')).status,200);
  assert.equal(sql("SELECT count(*) FROM rs_feed.clock WHERE sku='rollback'"),'0');
  sql("UPDATE rs_feed.products SET label=NULL,amount=-9223372036854775808,available=false WHERE sku='000042'");
  await run();
  assert.equal(ack(),'2');
  const updated=(await request('/feed/_doc/000042')).text;
  assert.ok(/"amount":-9223372036854775808/.test(updated));
  assert.equal(JSON.parse(updated)._source.label,null);
  sql("INSERT INTO rs_feed.products VALUES ('p1','ok',42,true),('p2','retry',42,true)");
  fault='partial';
  await run(1);
  assert.equal(sql("SELECT acknowledged FROM rs_feed.clock WHERE sku='p1'"),'1');
  assert.equal(sql("SELECT acknowledged FROM rs_feed.clock WHERE sku='p2'"),'0');
  await run();
  assert.equal(sql("SELECT acknowledged FROM rs_feed.clock WHERE sku='p2'"),'1');
  assert.equal(JSON.parse((await request('/feed/_doc/p2')).text)._source.amount,42);
  sql("DELETE FROM rs_feed.products WHERE sku='000042'");
  await crash();
  assert.equal(ack(),'2');
  assert.equal((await request('/feed/_doc/000042')).status,404);
  fault='bad-version';
  await run(1);
  assert.equal(ack(),'2');
  await run();
  assert.ok(retriedDelete);
  assert.equal(ack(),'3');
  if(process.argv[2]) {
    execute('pg_ctl',['-D',db,'-l',join(dir,'pg.log'),'-o',"-c listen_addresses='' -k "+dir+' -p 5432','-m','fast','-w','restart']);
    await delay(65000);
    assert.equal(ack(),'3');
    assert.equal(sql("SELECT count(*) FROM rs_feed.events WHERE sku='000042'"),'3');
  }
  const before=writes;
  await run();
  assert.equal(writes,before);
  assert.equal((await request('/feed/_doc/000042')).status,404);
  sql("INSERT INTO rs_feed.products VALUES('000042','again',1,true)");
  const live=launch(true);
  await until(async()=>ack()==='4');
  assert.equal(JSON.parse((await request('/feed/_doc/000042')).text)._version,4);
  sql("UPDATE rs_feed.products SET amount=7 WHERE sku='000042'");
  await until(async()=>ack()==='5');
  live.proc.kill('SIGTERM');
  await live.done;
  assert.equal(JSON.parse((await request('/feed/_doc/000042')).text)._source.amount,7);
  await until(async()=>sql("SELECT count(*) FROM pg_locks WHERE locktype='advisory'")==='0');
  assert.equal((await request('/feed','DELETE')).status,200);
  sql("DELETE FROM rs_feed.products WHERE sku='000042'");
  await run(1);
  assert.equal(ack(),'5');
  assert.equal((await request('/feed')).status,404);
  const replacement=JSON.stringify({mappings:{properties:{sku:{type:'keyword'}}}});
  assert.equal((await request('/feed','PUT',replacement,{'content-type':'application/json'})).status,200);
  await run(1);
  assert.equal(ack(),'5');
  console.log('PostgreSQL outbox passed: late commit, rollback, crash/retry, partial failure, delete, ID reuse, follow, missing and replaced targets'+(process.argv[2]?', 65s expiry':''));
}

function install() {
  const path=join(root,'tools/postgres-outbox.sql');
  if (process.argv[2]!=='--snapshot') return execute('psql',[...psql,'-f',path]);
  const script=readFileSync(path,'utf8');
  // Populate only this new private table inside its creation transaction.
  // Never disable an existing trigger or touch any external table.
  const boundary='CREATE TRIGGER product_event ';
  assert.equal(script.split(boundary).length,2);
  sql(script.replace(boundary,`
    INSERT INTO rs_feed.products
    SELECT 'p'||lpad(i::text,3,'0'), 'Item '||i, i*10, i%2=0 FROM generate_series(1,70) i;
    `+boundary));
  assert.equal(sql('SELECT count(*) FROM rs_feed.products'),'70');
  assert.equal(sql('SELECT count(*) FROM rs_feed.events'),'0');
}

async function snapshotProbe() {
  execute('psql',[...psql,'-f',join(root,'tools/postgres-snapshot.sql')]);
  const id=randomUUID();
  const capture=`SELECT rs_feed.capture_snapshot('${id}');`;
  const step=`SELECT rs_feed.backfill_snapshot('${id}');`;
  const pending=()=>sql('SELECT count(*) FROM rs_feed.snapshot_rows');
  const events=()=>sql('SELECT count(*) FROM rs_feed.events');
  const wrongIdentity=fn=>{
    const cmd=spawnSync('psql',psql,{env,encoding:'utf8',timeout:5000,
      input:`SELECT rs_feed.${fn}('${randomUUID()}');`});
    assert.equal(cmd.status,3);
    assert.match(cmd.stderr,/snapshot identity mismatch/);
  };
  wrongIdentity('backfill_snapshot');
  // Capture an older version of p040 while its update holds ticket 1.
  const late=child('psql',psql);
  late.stdin.write("BEGIN; UPDATE rs_feed.products SET label='late' WHERE sku='p040'; SELECT 'staged';\n");
  await waitLine(late,/^staged$/);
  assert.equal(sql(capture),'70');
  assert.equal(sql("SELECT payload->>'label' FROM rs_feed.snapshot_rows WHERE sku='p040'"),'Item 40');
  assert.equal(sql('BEGIN; '+step+' ROLLBACK;'),'32');
  assert.equal(pending(),'70');
  assert.equal(events(),'0');
  assert.equal(sql(step),'32');
  assert.equal(pending(),'38');
  assert.equal(sql(capture),'0');
  assert.equal(pending(),'38');
  // Change previously processed and still pending keys in one transaction.
  sql(`BEGIN;
    UPDATE rs_feed.products SET label=NULL,amount=9007199254740993 WHERE sku='p001';
    DELETE FROM rs_feed.products WHERE sku IN ('p002','p053');
    UPDATE rs_feed.products SET available=false,amount=-9223372036854775808 WHERE sku='p052';
    INSERT INTO rs_feed.products VALUES ('p071','added',0,true);
    COMMIT;`);
  await crash();
  assert.equal(sql('SELECT sum(acknowledged) FROM rs_feed.clock'),'0');
  await run();
  assert.equal((await request('/feed/_doc/p040')).status,404);
  assert.equal(sql('SELECT count(*) FROM rs_feed.clock WHERE acknowledged>0'),'35');

  // Observe the actual lock wait, rather than relying on a sleep. This batch
  // would resurrect stale snapshot data without the per-key clock check.
  const batch=child('psql',psql);
  const closed=once(batch,'close');
  let consumed='';
  batch.stdout.on('data',chunk=>{consumed+=chunk;});
  batch.stdin.end("SET application_name='fixture-backfill'; SET statement_timeout='15s'; "+step+"\n");
  await until(async()=>sql(`SELECT count(*) FROM pg_stat_activity
    WHERE application_name='fixture-backfill' AND cardinality(pg_blocking_pids(pid))>0`)==='1');
  const committed=once(late,'close');
  late.stdin.end('COMMIT;\n');
  assert.equal((await committed)[0],0);
  assert.equal((await closed)[0],0);
  assert.equal(consumed.trim(),'32');
  assert.equal(sql("SELECT ticket FROM rs_feed.events WHERE sku='p040'"),'1');
  assert.equal(pending(),'6');
  execute('pg_ctl',['-D',db,'-l',join(dir,'pg.log'),'-o',"-c listen_addresses='' -k "+dir+' -p 5432','-m','fast','-w','restart']);
  assert.equal(sql(capture),'0');
  wrongIdentity('capture_snapshot');
  wrongIdentity('backfill_snapshot');
  assert.equal(pending(),'6');
  assert.equal(sql(step),'6');
  assert.equal(sql(step),'0');
  assert.equal(sql(capture),'0');
  assert.equal(events(),'73');
  await run();
  const before=writes;
  assert.equal(sql(step),'0');
  await run();
  assert.equal(writes,before);
  assert.equal(events(),'73');
  assert.equal(sql('SELECT count(*) FROM rs_feed.clock WHERE issued<>acknowledged'),'0');
  assert.equal(sql('SELECT count(*) FROM rs_feed.products'),'69');
  assert.equal(sql(`SELECT count(*) FROM rs_feed.events
    WHERE (sku='p040' AND payload->>'label'='late')
       OR (sku='p053' AND payload IS NULL)
       OR (sku='p052' AND payload->>'amount'='-9223372036854775808')`),'3');
  // Check every live key, field and exact version. The count excludes extras.
  const expected=sql(`SELECT json_build_array(p.sku,p.label,p.amount::text,p.available,c.issued)
    FROM rs_feed.products p JOIN rs_feed.clock c USING (sku) ORDER BY p.sku`).split('\n');
  assert.equal(expected.length,69);
  assert.equal(JSON.parse((await request('/feed/_count')).text).count,expected.length);
  for(const line of expected) {
    const [sku,label,amount,available,version]=JSON.parse(line);
    const reply=await request('/feed/_doc/'+sku);
    assert.equal(reply.status,200);
    const row=JSON.parse(reply.text,(key,value,ctx)=>key==='amount'?ctx.source:value);
    assert.equal(row._id,sku);
    assert.equal(row._version,version);
    assert.deepEqual(row._source,{sku,label,amount,available});
  }
  for(const sku of ['p002','p053']) assert.equal((await request('/feed/_doc/'+sku)).status,404);
  console.log('Snapshot catch-up passed: 70 staged, batches 32/32/6, 73 events, 69 exact documents, two absent IDs, no replay');
}

try{
  execute('initdb',['-D',db,'--auth-local=trust','--auth-host=reject','--encoding=UTF8','--locale=C','--username=fixture']);
  execute('pg_ctl',['-D',db,'-l',join(dir,'pg.log'),'-o',"-c listen_addresses='' -k "+dir+' -p 5432','-w','start']);
  assert.equal(sql('SHOW listen_addresses'),'');
  install();
  const auth=join(dir,'auth');
  writeFileSync(auth,token+' admin\n',{mode:0o600});
  rust=child(resolve(process.env.CARGO_TARGET_DIR||join(root,'target'),'debug/rustsearch'),
    ['--data',join(dir,'data'),'--bind','127.0.0.1:0','--auth-file',auth]);
  port=(await waitLine(rust,/^RustSearch listening on http:\/\/127\.0\.0\.1:[0-9]+$/)).split(':').at(-1);
  relay.listen(0,'127.0.0.1');
  await once(relay,'listening');
  if (process.argv[2]==='--snapshot') await snapshotProbe();
  else await liveProbe();
}finally{
  relay.closeAllConnections();
  relay.close();
  for(const proc of peers)proc.kill('SIGKILL');
  if(existsSync(join(db,'postmaster.pid')))execute('pg_ctl',['-D',db,'-m','fast','-w','stop']);
  rmSync(dir,{recursive:true,force:true});
}
