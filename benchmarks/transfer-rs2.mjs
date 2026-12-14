// Disposable stores only. No SSH process, credentials or network connection.
import assert from 'node:assert/strict';
import {spawn,spawnSync} from 'node:child_process';
import {once} from 'node:events';
import {pipeline} from 'node:stream/promises';
import {createHash} from 'node:crypto';
import {mkdirSync,mkdtempSync,readFileSync,readdirSync,realpathSync,rmSync,
  statSync,symlinkSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {crc32} from 'node:zlib';

const root=fileURLToPath(new URL('../',import.meta.url));
const binary=resolve(process.argv[2]??join(process.env.CARGO_TARGET_DIR??join(root,'target'),'debug/rustsearch'));
const backup=join(root,'tools/backup-rs2.mjs'),transfer=join(root,'tools/transfer-rs2.mjs');
const hash=data=>createHash('sha256').update(data).digest('hex');
process.umask(0o077);
const work=mkdtempSync(join(realpathSync(tmpdir()),'transfer-'));
const source=join(work,'source'),destination=join(work,'destination');
const inventory=path=>readdirSync(path).sort().map(name=>{
  const file=join(path,name);
  return [name,hash(readFileSync(file)),statSync(file).mtimeMs,statSync(file).ino];
});

function run(command,input,code=0,env=process.env) {
  const r=spawnSync(process.execPath,command,{input,env,timeout:30000,maxBuffer:2**20});
  assert.equal(r.status,code);
  assert.ok(!r.stderr.includes('PRIVATE'));
  if (!code) {
    assert.equal(r.stderr.length,0);
    return command[1]==='send'?r.stdout:JSON.parse(r.stdout);
  }
  assert.equal(r.stdout.length,0);
  assert.match(r.stderr.toString(),code===2?/publication uncertain/:/Transfer rejected/);
}
async function pipeTransfer(id) {
  const options={stdio:['pipe','pipe','ignore'],timeout:30000};
  const sender=spawn(process.execPath,[transfer,'send',source,id],options);
  const receiver=spawn(process.execPath,[transfer,'receive',destination,id],options);
  let result='';
  receiver.stdout.on('data',data=>{result+=data;});
  const [send,receive]=await Promise.all([once(sender,'close'),once(receiver,'close'),
    pipeline(sender.stdout,receiver.stdin)]);
  assert.deepEqual(send,[0,null]);
  assert.deepEqual(receive,[0,null]);
  return JSON.parse(result);
}
function revision(id) {
  const lines=[['rs2-'+String(id).repeat(20)],['books',{label:'text'},false]];
  for(let n=0;n<512;n++) lines.push([null,String(n),{label:'PRIVATE '+n+' '+ 'x'.repeat(700)},1]);
  if(id===2) lines.push([null,'new',{label:'revised'},2]);
  lines.push([null,{}]);
  const data=lines.map(row=>JSON.stringify(row)+'\n').join('');
  const bytes=Buffer.from(data+crc32(data)+'\n');
  const snapshot=join(work,'snap'+id);
  writeFileSync(snapshot,bytes);
  const {manifest}=run([backup,'save',snapshot,source]);
  const sent=run([transfer,'send',source,manifest]);
  assert.deepEqual(sent,bytes);
  return {manifest,sent};
}

try {
  mkdirSync(source);
  mkdirSync(destination);
  const first=revision(1),second=revision(2),original=inventory(source);
  const receive=(store,id)=>[transfer,'receive',store,id];
  const b=receive(destination,second.manifest);
  const initial=await pipeTransfer(first.manifest);
  assert.equal(initial.manifest,first.manifest);
  const before=inventory(destination);
  const corrupt=Buffer.from(second.sent);
  corrupt[corrupt.indexOf('PRIVATE')]^=1;
  for (const bytes of [first.sent,Buffer.alloc(0),second.sent.subarray(0,-1),
      Buffer.concat([second.sent.subarray(0,200),second.sent.subarray(201)]),corrupt,
      Buffer.concat([second.sent,Buffer.from('x')])]) {
    run(b,bytes,1);
    assert.deepEqual(inventory(destination),before);
  }
  const link=join(work,'indirect');
  symlinkSync(destination,link);
  run(receive(link,second.manifest),second.sent,1);
  run([transfer,'send',link,first.manifest],undefined,1);
  run(receive(destination,'../bad'),second.sent,1);
  assert.deepEqual(inventory(destination),before);

  const update=run(b,second.sent);
  assert.equal(update.manifest,second.manifest);
  assert.ok(update.new_bytes>0 && update.reused_bytes>0);
  const after=inventory(destination);
  assert.deepEqual(after.filter(([name])=>before.some(([prior])=>prior===name)),before);
  assert.equal(run(b,second.sent).new_bytes,0);
  assert.deepEqual(inventory(destination),after);
  for (const [i,{manifest,sent}] of [first,second].entries()) {
    const file=join(work,'restored'+i);
    const result=run([backup,'restore',destination,manifest,file]);
    assert.equal(result.sha256,hash(sent));
    assert.deepEqual(readFileSync(file),sent);
    assert.equal(spawnSync(binary,['--data',join(work,'data'+i),'--restore',file],{timeout:30000}).status,0);
  }
  const damaged=join(work,'damaged');
  mkdirSync(damaged);
  writeFileSync(join(damaged,before.find(([name])=>name.startsWith('c-'))[0]),'PRIVATE');
  const invalid=inventory(damaged);
  run(receive(damaged,first.manifest),first.sent,1);
  assert.deepEqual(inventory(damaged),invalid);
  // Fail only the final destination's directory sync, after the first links.
  const partial=join(work,'partial'),fault=join(work,'fault.mjs');
  mkdirSync(partial);
  writeFileSync(fault,`import fs from 'node:fs';
    import {syncBuiltinESMExports} from 'node:module';
    const original=fs.fsyncSync;
    fs.fsyncSync=fd=>{if(fs.fstatSync(fd).ino===fs.statSync(process.env.TEST_DIR).ino)throw new Error();original(fd)};
    syncBuiltinESMExports();`);
  run(receive(partial,first.manifest),first.sent,2,{...process.env,TEST_DIR:partial,
    NODE_OPTIONS:'--import='+JSON.stringify(fault)});
  const leftovers=readdirSync(partial);
  assert.ok(leftovers.length && leftovers.every(name=>name.startsWith('c-')));
  assert.equal(run(receive(partial,first.manifest),first.sent).manifest,first.manifest);
  assert.deepEqual(inventory(source),original);
  console.log(JSON.stringify({first:initial.bytes,second:update.bytes,added:update.new_bytes,reused:update.reused_bytes}));
} finally {
  rmSync(work,{recursive:true,force:true});
}
