// Local CLI processes and fixed fixtures. Never accepts an address or real token.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {once} from 'node:events';
import {copyFileSync,mkdirSync,mkdtempSync,readFileSync,renameSync,rmSync,writeFileSync} from 'node:fs';
import {createServer} from 'node:http';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';

const root=mkdtempSync(join(tmpdir(),'replication-monitor-'));
const tokens=['publisher','replica','restricted'].map(()=>randomBytes(32).toString('hex'));
const files=tokens.map((_,i)=>join(root,'secret'+i));
const children=[];
const inbox=join(root,'inbox'),outbox=join(root,'outbox');
async function run(p,r,code,a=files[0],b=files[1]){
  const child=spawn(process.execPath,['tools/replication.mjs',String(p),a,String(r),b],{
    env:{},stdio:['ignore','pipe','pipe'],timeout:10000
  });
  const result=once(child,'close');
  let out='',err='';
  child.stdout.on('data',c=>{out+=c});
  child.stderr.on('data',c=>{err+=c});
  assert.ok((await result)[0]===code,'unexpected monitor result for expected exit '+code);
  assert.ok(![...tokens,root].some(s=>out.includes(s)||err.includes(s)),'sensitive output');
  const label=['matched',null,'mismatch','changing','error'][code];
  assert.equal(out,code===1?'':'rustsearch_replication_sample{state="'+label+'"} 1\n');
  assert.equal(err,code===1?'Replication monitoring failed.\n':'');
}

async function start(i){
  const grants=join(root,'grants'+i);
  writeFileSync(grants,tokens[i]+' admin\n'+tokens[2]+' monitor\n',{mode:0o600});
  const proc=spawn(process.argv[2]??'target/debug/rustsearch',['--data',join(root,'db'+i),
    '--auth-file',grants,'--bind','127.0.0.1:0',...(i?['--follow',inbox]:['--publish',outbox])],
    {stdio:['ignore','pipe','ignore'],timeout:45000});
  children.push([proc,once(proc,'close')]);
  const [line]=await once(createInterface({input:proc.stdout}),'line');
  const port=/^RustSearch listening on http:\/\/127\.0\.0\.1:(\d+)$/.exec(line)?.[1];
  assert.ok(port);
  return port;
}

async function real(){
  mkdirSync(inbox);
  const out=join(outbox,'current.rsnap'),file=join(inbox,'current.rsnap');
  function deliver(){
    copyFileSync(out,join(inbox,'next'));
    renameSync(join(inbox,'next'),file);
  }
  const p=await start(0);
  deliver();
  const r=await start(1);
  await run(p,r,0);
  await run(p,r,1,files[2]);
  await run(p,r,1,files[1],files[0]);
  await run(r,p,1,files[1],files[0]);
  async function checkReplica(stock){
    const reply=await fetch('http://127.0.0.1:'+r+'/books/_doc/a',{
      headers:{authorization:'Bearer '+tokens[1]},redirect:'error',signal:AbortSignal.timeout(3000)});
    assert.equal(reply.status,200);
    const doc=await reply.json();
    assert.equal(doc._version,stock);
    assert.deepEqual(doc._source,{stock});
  }
  async function waitError(expected){
    for(let i=0;i<100;i++){
      const reply=await fetch('http://127.0.0.1:'+r+'/_rustsearch/replication',{
        headers:{authorization:'Bearer '+tokens[1]},redirect:'error',signal:AbortSignal.timeout(3000)});
      assert.equal(reply.status,200);
      if((await reply.json()).error===expected)return;
      await delay(100);
    }
    assert.fail('replica error flag did not converge');
  }
  for(const stock of [1,2]){
    const body=JSON.stringify({stock});
    const response=await fetch('http://127.0.0.1:'+p+'/books/_doc/a',{method:'PUT',body,
      headers:{authorization:'Bearer '+tokens[0],'content-type':'application/json'},redirect:'error',signal:AbortSignal.timeout(5000)});
    assert.equal(response.status,stock===1?201:200);
    assert.equal((await response.json())._version,stock);
    const published=()=>readFileSync(out,'utf8').includes(body);
    for(let n=0;n<150 && !published();n++)await delay(100);
    assert.ok(published(),'publisher did not export the expected document');
    await run(p,r,2);
    renameSync(file,join(root,'held-'+stock));
    await waitError(true);
    await run(p,r,4);
    if(stock===2)await checkReplica(1);
    deliver();
    await waitError(false);
    await run(p,r,0);
    await checkReplica(stock);
  }
}

async function fixtures(){
  const servers=[],queues=[[],[]];
  const sample=(role,n)=>JSON.stringify({role,error:false,generation:'rs2-'+String(n).padStart(20,'0')});
  const a=sample('primary',1),b=sample('primary',2),old=sample('replica',1),current=sample('replica',2);
  try{
    for(let i=0;i<2;i++){
      const server=createServer((req,res)=>{
        assert.ok(req.headers.authorization==='Bearer '+tokens[i]);
        assert.equal(req.method,'GET');
        assert.equal(req.url,'/_rustsearch/replication');
        const answer=queues[i].shift();
        assert.ok(answer,'unexpected request');
        if(answer==='redirect')return res.writeHead(307,{location:'/other'}).end();
        res.writeHead(200,{'content-type':'application/json'}).end(answer);
      });
      servers.push(server);
      server.listen(0,'127.0.0.1');
      await once(server,'listening');
    }
    const [p,r]=servers.map(s=>s.address().port);
    await run(p,p,1);
    await run(p,r,1,files[0],files[0]);
    for(const invalid of ['redirect',a+' '.repeat(4096),a.replace('{','{"error":true,'),a.replace('false','null')]){
      queues[0].push(invalid);
      await run(p,r,1);
    }
    const rs3=a.replace('rs2-','rs3-');
    queues[0].push(rs3,rs3);
    queues[1].push(old.replace('rs2-','rs3-'));
    await run(p,r,0);
    queues[0].push(a,b,b,b,a,b,a,b);
    queues[1].push(old,current,old,old);
    await run(p,r,0);
    await run(p,r,3);
    assert.deepEqual(queues,[[],[]]);
  }finally{for(const server of servers)server.close()}
}

try{
  tokens.forEach((v,i)=>writeFileSync(files[i],v+'\n',{mode:0o600}));
  await fixtures();
  await real();
  console.log('Replica monitor passed: access, changing generations, frozen inbox, two missing snapshots and verified catch-ups.');
}finally{
  for(const [proc,closed] of children.reverse()){proc.kill();await closed}
  rmSync(root,{recursive:true,force:true});
}
