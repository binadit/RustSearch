// Real loopback CLI plus deterministic private fixtures for counter changes.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {once} from 'node:events';
import {chmodSync,mkdtempSync,rmSync,symlinkSync,writeFileSync} from 'node:fs';
import {createServer} from 'node:http';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {createInterface} from 'node:readline';

const dir=mkdtempSync(join(tmpdir(),'admission-'));
const token=randomBytes(32).toString('hex'),scoped=randomBytes(32).toString('hex');
const secret=join(dir,'token'), grants=join(dir,'grants');
function store(file,data){writeFileSync(file,data,{mode:0o600})}
async function run(port,expected,{file=secret,args=[],env={}}={}){
  const start=Math.floor(Date.now()/1000);
  const child=spawn(process.execPath,['tools/admission.mjs',String(port),file,...args],{
    stdio:['ignore','pipe','pipe'],env:{...env},timeout:8000
  });
  const result=once(child,'close');
  let out='',err='';
  child.stdout.on('data',chunk=>{out+=chunk});
  child.stderr.on('data',chunk=>{err+=chunk});
  const [code]=await result;
  assert.ok(![token,scoped,dir].some(s=>out.includes(s)||err.includes(s)),'sensitive output');
  assert.equal(code,expected);
  if(code===1){
    assert.equal(out,'');
    assert.equal(err,'Admission monitoring failed.\n');
  }else{
    const timestamp=Number(/\nrustsearch_admission_observed_seconds (\d+)\n$/.exec(out)?.[1]);
    assert.ok(timestamp>=start && timestamp<=Math.floor(Date.now()/1000),'missing or stale observation time');
    assert.match(out,/^rustsearch_admission_worker_limit 16$/m);
    assert.match(out,/^rustsearch_admission_wait_timeout_seconds 0.25$/m);
    assert.match(out,/^# TYPE rustsearch_admission_rejected_total counter$/m);
    assert.equal(out.trim().split('\n').filter(l=>l.startsWith('rustsearch_admission_rejected_total{')).length,3);
    assert.equal(err,expected===2?'Warning: new admission rejections detected.\n':'');
  }
  return out;
}
async function age(data,expected){
  const child=spawn(process.execPath,['tools/admission-age.mjs','90'],{
    stdio:['pipe','pipe','pipe'],env:{},timeout:5000
  });
  const result=once(child,'close');
  let out='',err='';
  child.stdout.on('data',chunk=>{out+=chunk});
  child.stderr.on('data',chunk=>{err+=chunk});
  child.stdin.end(data);
  assert.equal((await result)[0],expected);
  assert.equal(out,['fresh','invalid','stale','missing'][expected]+'\n');
  assert.equal(err,'');
}
async function real(){
  const cli=spawn(process.argv[2]??'target/release/rustsearch',['--data',join(dir,'data'),'--auth-file',grants,'--bind','127.0.0.1:0'],
    {stdio:['ignore','pipe','ignore'],timeout:20000});
  const closed=once(cli,'close');
  try{
    const lines=createInterface({input:cli.stdout});
    const [line]=await once(lines,'line');
    const port=new URL(line.slice('RustSearch listening on '.length)).port;
    const out=await run(port,0);
    assert.match(out,/^rustsearch_admission_rejected_total\{reason="timeout"\} 0$/m);
    assert.match(out,/^rustsearch_admission_indexing_body_bytes 0$/m);
    assert.match(out,/^rustsearch_admission_indexing_body_peak_bytes 0$/m);
    assert.doesNotMatch(out,/increased|reset_detected/);
    await run(port,1,{file:join(dir,'scoped')});
  }finally{cli.kill();await closed}
}
async function fixtures(){
  const sample=(a,b,c)=>JSON.stringify({worker_limit:16,workers_in_use:8,queue_limit:160,waiting:6,
    wait_timeout_ms:250,rejected:{nonqueueable:a,queue_full:b,timeout:c}});
  let answers=[],received=0;
  const server=createServer((req,res)=>{
    received++;
    assert.ok(req.headers.authorization==='Bearer '+token,'wrong bearer');
    assert.equal(req.method,'GET');
    assert.equal(req.url,'/_rustsearch/admission');
    const answer=answers.shift();
    assert.ok(answer,'unexpected request or followed redirect');
    if(answer==='redirect')return res.writeHead(307,{location:'/_rustsearch/admission'}).end();
    if(answer==='stall')return;
    res.writeHead(200,{'content-type':'application/json'}).end(answer);
  });
  server.listen(0,'127.0.0.1');
  await once(server,'listening');
  try{
    const port=server.address().port;
    const args=['--compare-ms','100'];
    answers=[sample(0,0,0)];
    await run(port,0,{env:{NODE_USE_ENV_PROXY:'1',HTTP_PROXY:'http://127.0.0.1:1'}});
    assert.equal(answers.length,0);
    for(const [a,b,code,reset] of [
      [[1,2,3],[1,2,3],0,0], [[1,2,3],[1,3,3],2,0],
      [[1,2,3],[0,0,0],0,1], [[1,2,3],[0,1,0],2,1]
    ]){
      answers=[sample(...a),sample(...b)];
      const out=await run(port,code,{args});
      assert.ok(out.includes('rustsearch_admission_reset_detected '+reset+'\n'));
      assert.ok(out.includes('rustsearch_admission_rejections_increased '+Number(code===2)+'\n'));
    }
    const usage=extra=>JSON.stringify({...JSON.parse(sample(0,0,0)),...extra});
    answers=[usage({indexing_body_bytes:42,indexing_body_peak_bytes:51})];
    const gauges=await run(port,0);
    assert.match(gauges,/^rustsearch_admission_indexing_body_bytes 42$/m);
    assert.match(gauges,/^rustsearch_admission_indexing_body_peak_bytes 51$/m);
    for(const invalid of [{indexing_body_bytes:4},{indexing_body_peak_bytes:5},
      {indexing_body_bytes:6,indexing_body_peak_bytes:3}]){
      answers=[usage(invalid)];
      await run(port,1);
    }
    const big=n=>sample(1,2,0).replace('"timeout":0','"timeout":'+n);
    answers=[big('18446744073709551614'),big('18446744073709551615')];
    const out=await run(port,2,{args});
    assert.ok(out.includes(' 18446744073709551615\n'));
    await age(out,0); // Rejections do not invalidate a measurement.
    const now=Math.floor(Date.now()/1000);
    const at=n=>out.replace(/observed_seconds \d+\n$/,'observed_seconds '+n+'\n');
    const retained=at(now-120);
    for(let i=0;i<2;i++){
      answers=[sample(0,0,0),'redirect'];
      await age(await run(port,1,{args}),3);
      await age(retained,2);
    }
    answers=[sample(0,0,0)];
    await age(await run(port,0),0);
    await age(at(now+3600),1);
    await age(out+out,1);
    await age(out.trim(),1);
    await age(at(token),1);
    await age(' '.repeat(4097),1);
    await age('rustsearch_admission_waiting 0\n',3);
    answers=[sample(0,0,0),'redirect'];
    await run(port,1,{args});
    for(const data of ['redirect',token,' '.repeat(4100)+sample(1,2,3),sample(-1,0,0),
      big('18446744073709551616'),sample(0,0,0).replace('16,','16,"worker_limit":16,'),'stall']){
      answers=[data];await run(port,1);
    }
    answers=[];
    const prior=received;
    chmodSync(secret,0o644);
    await run(port,1);
    chmodSync(secret,0o600);
    symlinkSync(secret,join(dir,'link'));
    for(const name of ['link','grants'])await run(port,1,{file:join(dir,name)});
    await run(port,1,{env:{NODE_DEBUG:'http'}});
    await run('http://127.0.0.1:'+port,1);
    await run(port,1,{args:['--compare-ms','30001']});
    await run(port,1,{args:['--compare-ms','99']});
    assert.equal(received,prior);
  }finally{server.closeAllConnections();server.close()}
}
try{
  store(grants,token+' monitor\n'+scoped+' read:catalog\n');
  store(secret,token+'\n');
  store(join(dir,'scoped'),scoped);
  await real();
  await fixtures();
  console.log('Admission metrics, authorization, counter changes and failure paths passed.');
}finally{rmSync(dir,{recursive:true,force:true})}
