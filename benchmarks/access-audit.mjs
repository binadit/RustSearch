// Test fixed response metadata from a private loopback CLI.
import assert from 'node:assert/strict';
import {spawn,spawnSync} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {once} from 'node:events';
import {mkdtempSync,rmSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {createInterface} from 'node:readline';

const bin=process.argv[2];
assert.ok(bin);
const dir=mkdtempSync(join(tmpdir(),'access-audit-'));
const grants=join(dir,'grants'),key=()=>randomBytes(32).toString('hex');
const admin=key(),reader=key(),secret=key();
const flags=['--data',join(dir,'data'),'--bind','127.0.0.1:0'];
async function run(enabled){
  const child=spawn(bin,[...flags,'--auth-file',grants,...enabled?['--audit-access']:[]],
    {stdio:['ignore','pipe','pipe'],timeout:20000});
  let err='';
  child.stderr.on('data',data=>{err+=data});
  const closed=once(child,'close');
  try{
    const lines=createInterface({input:child.stdout});
    const line=await Promise.race([once(lines,'line').then(v=>v[0]),closed.then(()=>null)]);
    lines.close();
    const base=/^RustSearch listening on (http:\/\/127\.0\.0\.1:\d+)$/.exec(line)?.[1];
    assert.ok(base,'server did not start');
    const expected=[];
    async function send(token,method,path,body,status){
      const res=await fetch(base+path,{method,headers:{authorization:'Bearer '+token,'content-type':'application/json'},
        body,redirect:'error',signal:AbortSignal.timeout(5000)});
      await res.arrayBuffer();
      assert.equal(res.status,status);
      expected.push([method,status]);
    }
    await send(secret,'GET','/private/_count?q='+secret,undefined,401);
    await send(reader,'GET','/other/_doc/'+secret,undefined,403);
    await send(admin,'PUT','/private/_doc/'+secret,JSON.stringify({message:secret}),enabled?200:201);
    await send(reader,'POST','/private/_search',JSON.stringify({query:{match:{message:secret}}}),200);
    await send(reader,'POST','/private/_search','{',400);
    child.kill('SIGINT');
    assert.equal((await closed)[0],0);
    for(const value of [admin,reader,secret,'private','other',dir,'message'])assert.ok(!err.includes(value));
    if(!enabled)return assert.equal(err,'');
    const events=err.trim().split('\n').map(line=>JSON.parse(line));
    assert.equal(events.length,expected.length);
    events.forEach((event,i)=>{
      const [method,status]=expected[i];
      assert.ok(Number.isSafeInteger(event.unix_ms)&&event.unix_ms>0);
      assert.deepEqual(event,{event:'access_response',unix_ms:event.unix_ms,method,status,dropped:0});
    });
  }finally{child.kill();await closed}
}
try{
  writeFileSync(grants,admin+' admin\n'+reader+' read:private\n',{mode:0o600});
  await run(false);
  await run(true);
  for(const args of [['--audit-access'],['--auth-file',grants,'--audit-access','--audit-access']]){
    const result=spawnSync(bin,[...flags,...args],{timeout:3000});
    assert.equal(result.status,1);
  }
  console.log('Private access audit passed: off/on, 401/403/200/400, redaction, shutdown and invalid flags.');
}finally{rmSync(dir,{recursive:true,force:true})}
