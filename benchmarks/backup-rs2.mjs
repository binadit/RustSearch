// Two real snapshots, an offline store and independent CLI restores.
import assert from 'node:assert/strict';
import {spawn,spawnSync} from 'node:child_process';
import {createHash,randomBytes} from 'node:crypto';
import {once} from 'node:events';
import {copyFileSync,existsSync,mkdirSync,mkdtempSync,readFileSync,readdirSync,realpathSync,
  renameSync,rmSync,statSync,symlinkSync,unlinkSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {crc32} from 'node:zlib';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';
import {fileURLToPath} from 'node:url';

const root=fileURLToPath(new URL('../',import.meta.url));
const binary=resolve(process.argv[2]??join(process.env.CARGO_TARGET_DIR??join(root,'target'),'debug/rustsearch'));
const tool=join(root,'tools/backup-rs2.mjs');
process.umask(0o077);
const work=mkdtempSync(join(realpathSync(tmpdir()),'rs-backup-'));
const store=join(work,'store'), feed=join(work,'feed'), auth=join(work,'auth');
const token=randomBytes(32).toString('hex');
const hash=data=>createHash('sha256').update(data).digest('hex');
const inventory=()=>readdirSync(store).sort().map(name=>[name,hash(readFileSync(join(store,name))),statSync(join(store,name)).mtimeMs]);
let cli,url;

async function start(path,options=[]) {
  cli=spawn(binary,['--data',path,'--bind','127.0.0.1:0','--auth-file',auth,...options],{stdio:['ignore','pipe','ignore']});
  const lines=createInterface({input:cli.stdout});
  const [line]=await once(lines,'line',{signal:AbortSignal.timeout(15000)});
  lines.close();
  assert.match(line,/^RustSearch listening on http:\/\/127\.0\.0\.1:[0-9]+$/);
  url=line.split(' ').at(-1);
}
async function stop() {
  if (cli?.pid && cli.exitCode===null && cli.signalCode===null) {
    cli.kill('SIGINT');
    await once(cli,'close',{signal:AbortSignal.timeout(10000)});
  }
}
async function call(path,method='GET',body,status=200) {
  const r=await fetch(url+path,{method,body,redirect:'error',signal:AbortSignal.timeout(10000),
    headers:{authorization:'Bearer '+token,'content-type':path.endsWith('_bulk')?'application/x-ndjson':'application/json'}});
  assert.equal(r.status,status);
  return r.json();
}
function invoke(args,code=0,flags=[]) {
  const r=spawnSync(process.execPath,[...flags,tool,...args],{encoding:'utf8',timeout:30000});
  assert.equal(r.status,code);
  assert.ok(!(r.stdout+r.stderr).includes('PRIVATE'));
  if (!code) {
    assert.equal(r.stderr,'');
    return JSON.parse(r.stdout);
  }
  assert.equal(r.stdout,'');
  assert.equal(r.stderr,code===2?'Backup publication uncertain, inspect destination before retrying\n':'Invalid or unavailable rs2 backup\n');
}
async function capture() {
  const primary=join(work,'primary');
  await start(primary);
  const items=Array.from({length:512},(_,i)=>JSON.stringify({index:{_id:String(i)}})+'\n'+
    JSON.stringify({label:'PRIVATE '+i+' '+ 'x'.repeat(700)})+'\n').join('');
  assert.equal((await call('/books/_bulk','POST',items)).errors,false);
  await stop();
  await start(primary,['--publish',feed]);
  const initial=await call('/_rustsearch/replication');
  const first=join(work,'one'),second=join(work,'two');
  copyFileSync(join(feed,'current.rsnap'),first);
  await call('/books/_doc/new','PUT','{"label":"new"}',201);
  for (let i=0;;i++) {
    assert.ok(i<150);
    const status=await call('/_rustsearch/replication');
    assert.equal(status.error,false);
    if (status.generation!==initial.generation) break;
    await delay(100);
  }
  copyFileSync(join(feed,'current.rsnap'),second);
  await stop();
  return [first,second];
}

async function run() {
  mkdirSync(store);
  writeFileSync(auth,token+' admin\n');
  const snapshots=await capture();
  const empty=inventory();
  const invalid=join(work,'invalid');
  for (const body of ['["rs1-abcdefghijklmnopqrst"]\n',
    '["rs2-abcdefghijklmnopqrst"]\n["books",{},false]\n',
    '["rs2-abcdefghijklmnopqrst"]\n[null,{}]\n']) {
    writeFileSync(invalid,body+crc32(body)+'\n');
    invoke(['save',invalid,store],1);
    assert.deepEqual(inventory(),empty);
  }
  writeFileSync(invalid,'x'.repeat(8*1024*1024)+'\n');
  invoke(['save',invalid,store],1);
  const indirect=join(work,'indirect');
  symlinkSync(work,indirect);
  invoke(['save',snapshots[0],join(indirect,'store')],1);
  invoke(['save',join(indirect,'one'),store],1);
  assert.deepEqual(inventory(),empty);
  const first=invoke(['save',snapshots[0],store]);
  const before=inventory();
  const second=invoke(['save',snapshots[1],store]);
  assert.notEqual(first.manifest,second.manifest);
  assert.ok(second.reused_bytes>0 && second.new_bytes>0 && second.new_bytes<second.bytes);
  const after=inventory();
  assert.deepEqual(after.filter(([name])=>before.some(([prior])=>prior===name)),before);
  assert.equal(invoke(['save',snapshots[1],store]).new_bytes,0);
  assert.deepEqual(inventory(),after);
  for (const [i,snapshot] of [first,second].entries()) {
    const file=join(work,'restored'+i), data=join(work,'data'+i);
    invoke(['restore',store,snapshot.manifest,file]);
    invoke(['restore',store,snapshot.manifest,file],1);
    assert.deepEqual(readFileSync(file),readFileSync(snapshots[i]));
    assert.equal(statSync(file).mode&0o777,0o600);
    assert.equal(spawnSync(binary,['--data',data,'--restore',file],{timeout:30000}).status,0);
    await start(data);
    assert.equal((await call('/books/_count')).count,512+i);
    assert.equal((await call('/books/_doc/new','GET',undefined,i?200:404)).found,i===1);
    await stop();
  }
  const bad=join(work,'bad'), out=join(work,'unpublished');
  const bytes=readFileSync(snapshots[0]);
  bytes[bytes.indexOf('PRIVATE')]^=1;
  writeFileSync(bad,bytes);
  invoke(['save',bad,store],1);
  assert.deepEqual(inventory(),after);
  const link=join(work,'link');
  symlinkSync(snapshots[0],link);
  invoke(['save',link,store],1);
  invoke(['restore',store,first.manifest,link],1);
  invoke(['restore',store,'../one',out],1);
  const manifest=join(store,'m-'+first.manifest);
  const chunk=join(store,'c-'+JSON.parse(readFileSync(manifest)).chunks[0]);
  for (const path of [manifest,chunk]) {
    const backup=join(work,'held');
    renameSync(path,backup);
    invoke(['restore',store,first.manifest,out],1);
    symlinkSync(backup,path);
    invoke(['restore',store,first.manifest,out],1);
    unlinkSync(path);
    const broken=readFileSync(backup);
    broken[0]^=1;
    writeFileSync(path,broken);
    invoke(['restore',store,first.manifest,out],1);
    const damaged=inventory();
    invoke(['save',snapshots[0],store],1);
    assert.deepEqual(inventory(),damaged);
    assert.ok(!existsSync(out));
    unlinkSync(path);
    renameSync(backup,path);
  }
  const fault=join(work,'fault.mjs');
  writeFileSync(fault,`import fs from 'node:fs';
    import {syncBuiltinESMExports} from 'node:module';
    const original=fs.fsyncSync;
    fs.fsyncSync=fd=>{if(fs.fstatSync(fd).isDirectory())throw new Error();original(fd)};
    syncBuiltinESMExports();`);
  const interrupted=join(work,'partial');
  mkdirSync(interrupted);
  invoke(['save',snapshots[1],interrupted],2,['--import',fault]);
  const leftovers=readdirSync(interrupted);
  assert.ok(leftovers.length && leftovers.every(name=>name.startsWith('c-')));
  assert.equal(invoke(['save',snapshots[1],interrupted]).manifest,second.manifest);
  invoke(['restore',store,second.manifest,join(indirect,'forbidden')],1);
  invoke(['restore',store,second.manifest,join(store,'forbidden')],1);
  assert.deepEqual(inventory(),after);
  invoke(['restore',store,second.manifest,out],2,['--import',fault]);
  assert.deepEqual(readFileSync(out),readFileSync(snapshots[1]));
  console.log(JSON.stringify({first:first.bytes,second:second.bytes,reused:second.reused_bytes,added:second.new_bytes}));
}
try { await run(); }
finally { await stop(); rmSync(work,{recursive:true,force:true}); }
