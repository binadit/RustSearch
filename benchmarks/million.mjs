// Local, sequential and disposable. No URL argument and no external catalogue.
import {profileFor,verifyIsolation} from './isolated-profile.mjs';
import assert from 'node:assert/strict';
import {spawn,execFileSync} from 'node:child_process';
import {createHash,randomUUID} from 'node:crypto';
import {once} from 'node:events';
import {closeSync,cpSync,existsSync,lstatSync,mkdirSync,mkdtempSync,openSync,readFileSync,readdirSync,rmSync,statfsSync,writeFileSync} from 'node:fs';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {setTimeout as delay} from 'node:timers/promises';

const dist=process.env.OPENSEARCH_DIST;
const java=process.env.OPENSEARCH_JAVA_HOME;
const args=process.argv.slice(2);
const fourCpu=args.length===4 && args[0]==='--fifty-million' &&
  ['--isolated-smoke','--isolated-1m'].includes(args[1]) &&
  args[2]==='--refresh-ab' && args[3]==='--four-cpu';
if(fourCpu)args.pop();
const refreshAB=args.length===3 && args[0]==='--fifty-million' &&
  ['--isolated-smoke','--isolated-1m'].includes(args[1]) && args[2]==='--refresh-ab';
if(refreshAB)args.pop();
const concurrent=args[0]==='--concurrency';
const fifty=args[0]==='--fifty-million';
const large=fifty || args[0]==='--ten-million';
const mixed=args[0]==='--mixed';
const size=concurrent || large || mixed?args[1]:args[0];
const profile=fifty?profileFor(size):undefined;
const validFifty=options=>options.length===1 && (['--check','--smoke','--run'].includes(options[0]) || !!profileFor(options[0]));
assert.ok(mixed
  ? args.length===2 && ['--smoke','10000'].includes(size)
  : fifty
  ? validFifty(args.slice(1))
  : large
  ? args.length===1 || (args.length===2 && ['--check','--smoke'].includes(size))
  : concurrent
    ? args.length===2 && ['--smoke','100000','1000000'].includes(size)
    : args.length===0 || (args.length===1 && size==='--smoke'),
  'Usage: node benchmarks/million.mjs [--smoke | --concurrency {--smoke|100000|1000000} | --ten-million [--check|--smoke] | --fifty-million {--check|--smoke|--run|--isolated-{smoke,100k,1m,10m,25m,50m}} | --fifty-million --isolated-{smoke,1m} --refresh-ab [--four-cpu] | --mixed {--smoke|10000}]');
const isolated=profile?verifyIsolation(fourCpu?4:2):undefined;
const smoke=size==='--smoke' || size==='--isolated-smoke';
const shortQueries=smoke || size==='--isolated-100k';
const checkOnly=size==='--check';
const maximum=fifty?50_000_000:10_000_000;
const maxBatchBytes=fifty?628000:618000;
const count=profile?.[0] ?? (smoke?10000:large?maximum:concurrent?Number(size):1_000_000);
const first=large && smoke?maximum-count:0;
const binary=resolve('target/release/rustsearch');
if(!checkOnly){
  assert.ok(dist && java && existsSync(join(dist,'lib','opensearch-3.9.0.jar')) && existsSync(join(java,'bin','java')),
    'Set OPENSEARCH_DIST to a trusted OpenSearch 3.9.0 archive installation and OPENSEARCH_JAVA_HOME to JDK 21');
  assert.ok(existsSync(binary),'Build RustSearch in release mode first');
}
class Rejected extends Error {}
const batch=5000;
const gib=1024**3;
const dataLimit=(isolated?8:4)*gib, rssLimit=(isolated?8:4)*gib;
let peakGroup=0,peakData=0;
const root=checkOnly?'':mkdtempSync(join(tmpdir(),'million-'));
const cluster='million-'+randomUUID();
const catalog='/products-'+randomUUID();
const emit=row=>console.log(JSON.stringify(row));
const osHome=join(root,'opensearch');
let active,aborted=false;
for(const signal of ['SIGINT','SIGTERM'])process.on(signal,()=>{aborted=true;active?.kill('SIGTERM')});

function guard(){
  assert.ok(!aborted,'benchmark interrupted');
  const {blocks,bavail,bsize,files,ffree}=statfsSync(root);
  if(isolated){
    assert.ok(files>0 && ffree>files*0.15,'low tmpfs inode reserve');
    peakGroup=Math.max(peakGroup,isolated());
  }
  assert.ok((bavail-blocks*0.10)*bsize>25*gib,'less than 25 GiB headroom before 90% usage');
}
// Large and mixed modes. Sample outside individual requests, abort on a failed reading.
let minHostPct=100,peakServer=0,peakClient=0;
function memoryGuard(){
  if(!large && !mixed)return;
  if(isolated)peakGroup=Math.max(peakGroup,isolated());
  const opts={timeout:3000,maxBuffer:16384,encoding:'utf8',env:{LC_ALL:'C'}};
  let pct;
  if(process.platform==='darwin'){
    const report=execFileSync('/usr/bin/memory_pressure',['-Q'],opts);
    pct=Number(report.match(/System-wide memory free percentage:\s*(\d+)%/)?.[1]);
  }else if(process.platform==='linux'){
    const info=readFileSync('/proc/meminfo','utf8');
    pct=100*Number(info.match(/^MemAvailable:\s*(\d+)/m)?.[1])/Number(info.match(/^MemTotal:\s*(\d+)/m)?.[1]);
  }
  assert.ok(pct>=15 && pct<=100,'low or unavailable system memory headroom');
  minHostPct=Math.min(minHostPct,pct);
  peakClient=Math.max(peakClient,process.memoryUsage.rss());
  assert.ok(peakClient<gib,'monitoring client reached 1 GiB RSS');
  if(active){
    const rss=Number(execFileSync('/bin/ps',['-o','rss=','-p',String(active.pid)],opts))*1024;
    assert.ok(rss>0 && rss<rssLimit,'invalid server RSS or '+rssLimit/gib+' GiB limit reached');
    peakServer=Math.max(peakServer,rss);
  }
}
function bytes(dir){
  let total=0;
  for(const entry of readdirSync(dir,{withFileTypes:true})){
    const path=join(dir,entry.name);
    assert.ok(!entry.isSymbolicLink());
    total+=entry.isDirectory()?bytes(path):lstatSync(path).size;
  }
  peakData=Math.max(peakData,total);
  assert.ok(total<dataLimit,'limit of '+dataLimit/gib+' GiB per data directory reached');
  return total;
}
function prepare(){
  guard();
  memoryGuard();
  if(fifty && !smoke){
    const {blocks,bavail,bsize}=statfsSync(root);
    assert.ok((bavail-blocks*0.10)*bsize>35*gib,'need 10 GiB above the normal disk margin for 50M');
    setTimeout(()=>{
      console.error('50M time budget exhausted');
      aborted=true;
      active?.kill('SIGTERM');
    },4*3600*1000).unref();
  }
  mkdirSync(osHome);
  for(const part of ['bin','lib','agent','modules'])cpSync(join(dist,part),join(osHome,part),{recursive:true});
  for(const part of ['config','config/jvm.options.d','logs','plugins','tmp'])mkdirSync(join(osHome,part));
  writeFileSync(join(osHome,'config/jvm.options'),[
    '-Xms1g','-Xmx1g','-XX:+UseG1GC','-XX:ActiveProcessorCount='+(fourCpu?4:2),
    '-Djava.io.tmpdir=${OPENSEARCH_TMPDIR}','--add-modules=jdk.incubator.vector',
    '-javaagent:agent/opensearch-agent.jar','--add-opens=java.base/java.nio=ALL-UNNAMED',
    '-Dorg.apache.lucene.store.MMapDirectory.sharedArenaMaxPermits=1',''].join('\n'));
  writeFileSync(join(osHome,'config/log4j2.properties'),[
    'status = error','appender.console.type = Console','appender.console.name = console',
    'appender.console.layout.type = PatternLayout','appender.console.layout.pattern = %m%n',
    'rootLogger.level = warn','rootLogger.appenderRef.console.ref = console',''].join('\n'));
}
async function freePort(){
  const server=createServer().listen(0,'127.0.0.1');
  await once(server,'listening');
  const {port}=server.address();
  await new Promise(resolve=>server.close(resolve));
  return port;
}
async function withServer(engine,data,operation){
  guard();
  const os=engine==='opensearch';
  const port=os?await freePort():0;
  if(os)writeFileSync(join(osHome,'config/opensearch.yml'),[
    'cluster.name: '+cluster,'node.name: '+cluster,'discovery.type: single-node','network.host: 127.0.0.1',
    'http.port: '+port,'transport.port: 0','path.data: '+JSON.stringify(data),''].join('\n'));
  const opts=os?[join(osHome,'bin/opensearch')]:[binary,'--data',data,'--bind','127.0.0.1:0'];
  const logfile=join(root,'startup.log');
  const fd=openSync(logfile,'w');
  const start=performance.now();
  const child=spawn('nice',['-n','10',...opts],{cwd:os?osHome:root,stdio:['ignore',fd,fd],
    env:{PATH:'/usr/bin:/bin',HOME:root,TMPDIR:root,RAYON_NUM_THREADS:fourCpu?'4':'1',OPENSEARCH_JAVA_HOME:resolve(java),
      OPENSEARCH_TMPDIR:join(osHome,'tmp'),OPENSEARCH_PATH_CONF:join(osHome,'config')}});
  closeSync(fd);
  active=child;
  const closed=once(child,'close');
  let base;
  async function send(method,path,body,signal){
    assert.ok(!aborted && child.exitCode===null && !child.signalCode);
    const bulk=typeof body==='string';
    const timeout=AbortSignal.timeout(bulk?120000:30000);
    const res=await fetch(base+path,{method,headers:{'content-type':bulk?'application/x-ndjson':'application/json'},
      body:bulk?body:JSON.stringify(body),redirect:'error',signal:signal?AbortSignal.any([signal,timeout]):timeout});
    if(!res.ok){
      await res.body?.cancel();
      if(signal && res.status===429)throw new Rejected();
      throw new Error(method+' '+path+' HTTP '+res.status);
    }
    return res.json();
  }
  try{
    while(performance.now()-start<90000){
      if(child.exitCode!==null || child.signalCode)break;
      const bound=os?port:readFileSync(logfile,'utf8').match(/RustSearch listening on http:\/\/127\.0\.0\.1:(\d+)/)?.[1];
      if(bound){
        base='http://127.0.0.1:'+bound;
        const rootInfo=await send('GET','/').catch(()=>null);
        if(rootInfo){
          if(os){
            assert.equal(rootInfo.cluster_name,cluster);
            assert.equal(rootInfo.version.number,'3.9.0');
            const health=await send('GET','/_cluster/health?wait_for_status=green&timeout=60s');
            assert.equal(health.status,'green');
          }else assert.ok(rootInfo.version.number.endsWith('+main'),'expected local RustSearch main');
          return await operation(send,performance.now()-start,rootInfo.version.number);
        }
      }
      await delay(150);
    }
    throw Error(engine+' startup failed: '+readFileSync(logfile,'utf8').slice(-2000));
  }finally{
    child.kill('SIGTERM');
    const timer=setTimeout(()=>child.kill('SIGKILL'),30000);
    try{await closed}finally{clearTimeout(timer);active=undefined}
  }
}

function ean(id){
  assert.ok(Number.isSafeInteger(id) && id>=0 && id<maximum);
  const digits=String(id+100).padStart(12,'0');
  const checksum=[...digits].reduce((sum,d,i)=>sum+Number(d)*(i%2?3:1),0);
  return digits+(10-checksum%10)%10;
}
function product(id){
  return {name:'werkschoen serie'+Math.floor(id/100),ean:ean(id),size:38+id%10,
    color:'color'+(Math.floor(id/10)%10),price:6000+id%100*100};
}
const properties=Object.fromEntries(Object.entries({name:'text',ean:'keyword',size:'long',color:'keyword',price:'long'})
  .map(([field,type])=>[field,{type}]));
function payloadFor(start){
  const rows=[];
  for(let id=start;id<start+batch;id++){
    rows.push(JSON.stringify({index:{_id:String(id)}}),JSON.stringify(product(id)));
  }
  return rows.join('\n')+'\n';
}
let expectedHash;
async function populate(engine,data,phase){
  await withServer(engine,data,async(send,startup_ms,version)=>{
    const settings=engine==='opensearch'?{settings:{number_of_shards:1,number_of_replicas:0}}:{};
    const hash=createHash('sha256');
    const start=performance.now();
    const created=await send('PUT',catalog,{...settings,mappings:{properties}});
    assert.equal(created.acknowledged,true);
    let elapsed=0,source_bytes=0;
    for(let i=0;i<count;i+=batch){
      guard();
      if(i%(batch*10)===0){
        memoryGuard();
        // A background merge may unlink a file during this periodic check.
        try{bytes(data)}catch(error){if(error.code!=='ENOENT')throw error}
      }
      const payload=payloadFor(first+i);
      if(large)assert.ok(Buffer.byteLength(payload)<=maxBatchBytes);
      hash.update(payload);
      source_bytes+=Buffer.byteLength(payload);
      const before=performance.now();
      const result=await send('POST',catalog+'/_bulk?refresh='+(phase!=='final'),payload);
      elapsed+=performance.now()-before;
      assert.equal(result.errors,false);
      assert.equal(result.items.length,batch);
      assert.ok(result.items.every(({index},j)=>index.status===201 && index._id===String(first+i+j)));
      if((i+batch)%100000===0)console.error(engine,phase,i+batch);
    }
    if(large)assert.equal(source_bytes,profile?.[1] ?? (smoke?2*maxBatchBytes:fifty?6_257_777_890:1_233_777_890));
    const digest=hash.digest('hex');
    expectedHash??=digest;
    assert.equal(digest,expectedHash);
    if(phase==='final'){
      const refreshed=await send('POST',catalog+'/_refresh');
      assert.equal(refreshed._shards.failed,0);
      assert.ok(refreshed._shards.successful>0);
    }
    assert.equal((await send('POST',catalog+'/_count',{query:{match_all:{}}})).count,count);
    assert.equal((await send('POST',catalog+'/_flush'))._shards.failed,0);
    const build_ms=performance.now()-start;
    emit({engine,version,phase,startup_ms,count,batch,source_bytes,digest,build_ms,bulk_ms:elapsed,documents_s:count*1000/build_ms});
  });
  guard();
  emit({engine,phase,stopped_data_bytes:bytes(data)});
}

const types=['ean','match','filter','sort','facet'];
function queryId(i){
  // Coprime strides visit the entire range. Each large serial sample spans all deciles.
  return first+(i*(fifty?395963:large?79193:7919))%count;
}
function fixture(i){
  const id=queryId(i);
  const row=product(id);
  const match={match:{name:'serie'+Math.floor(id/100)}};
  const filters=[match,{term:{size:row.size}}];
  const type=types[i%types.length];
  const check=(body,total,verify)=>({type,body,verify:result=>{
    assert.equal(result._shards.failed,0);
    assert.equal(result.timed_out,false);
    assert.deepEqual(result.hits.total,{value:total,relation:'eq'});
    const hits=result.hits.hits;
    assert.equal(hits.length,Math.min(body.size??10,total));
    assert.equal(new Set(hits.map(hit=>hit._id)).size,hits.length);
    for(const hit of hits){
      assert.deepEqual(hit._source,product(Number(hit._id)));
      assert.equal(hit._source.name,row.name);
    }
    verify(hits,result.aggregations);
  }});
  switch(type){
    case 'ean':return check({query:{term:{ean:row.ean}}},1,h=>assert.equal(h[0]._id,String(id)));
    case 'match':return check({query:match},100,h=>assert.ok(h.every(hit=>hit._score>0)));
    case 'filter':return check({query:{bool:{filter:[...filters,{term:{color:row.color}}]}}},1,h=>assert.equal(h[0]._id,String(id)));
    case 'sort':return check({query:{bool:{filter:[...filters,{range:{price:{lt:11000}}}]}},sort:[{price:'asc'}]},5,
      hits=>assert.deepEqual(hits.map(h=>h._source.price),Array.from({length:5},(_,j)=>6000+(id%10)*100+j*1000)));
    case 'facet':return check({query:match,size:0,aggs:{colors:{terms:{field:'color',size:10}}}},100,
      (_,aggs)=>assert.deepEqual(aggs.colors.buckets.map(b=>[b.key,b.doc_count]).sort(),
        Array.from({length:10},(_,i)=>['color'+i,10])));
  }
}

async function serial(engine,send){
    const queries=Array.from({length:shortQueries?25:500},(_,i)=>fixture(i));
    for(const phase of ['first_pass','warm_1','warm_2','warm_3']){
      guard();
      memoryGuard();
      const latencies=[],errors=[];
      const start=performance.now();
      for(const [i,q] of queries.entries()){
        const before=performance.now();
        try{
          const result=await send('POST',catalog+'/_search',q.body);
          const elapsed=performance.now()-before;
          q.verify(result);
          latencies.push(elapsed);
        }catch(error){
          errors.push({i,type:q.type,message:error.message.slice(0,120)});
          if(errors.length>=5 || aborted)throw new Error(JSON.stringify(errors));
        }
      }
      const elapsed=performance.now()-start;
      const sorted=latencies.toSorted((a,b)=>a-b);
      const pct=p=>sorted[Math.ceil(p*sorted.length)-1];
      emit({engine,phase,requests:queries.length,errors,error_pct:errors.length*100/queries.length,
        p50_ms:pct(.50),p95_ms:pct(.95),p99_ms:pct(.99),successes_s:latencies.length*1000/elapsed,
        elapsed_ms:elapsed,latencies_ms:latencies});
      assert.equal(errors.length,0);
    }
}

// Fixed worker count, no retries. Assign slots in request order so 429s
// cannot silently shift the remaining query mix or the latency samples.
async function pass(engine,send,queries,concurrency,round){
  guard();
  memoryGuard();
  let next=0;
  const controller=new AbortController();
  const latencies=Array(queries.length).fill(null);
  const rejected=[];
  const byType=Object.fromEntries(types.map(type=>[type,0]));
  const start=performance.now();
  const worker=async()=>{
    while(next<queries.length && !controller.signal.aborted){
      const i=next++;
      const q=queries[i];
      const before=performance.now();
      try{
        const result=await send('POST',catalog+'/_search',q.body,controller.signal);
        const elapsed=performance.now()-before;
        q.verify(result);
        latencies[i]=elapsed;
      }catch(error){
        if(error instanceof Rejected){
          rejected.push({i,type:q.type,ms:performance.now()-before});
          byType[q.type]++;
          continue;
        }
        if(!controller.signal.aborted){
          controller.abort();
          throw new Error(engine+' concurrency '+concurrency+' request '+i+' '+q.type,{cause:error});
        }
      }
    }
  };
  await Promise.all(Array.from({length:concurrency},worker));
  const elapsed=performance.now()-start;
  const sorted=latencies.filter(ms=>ms!==null).sort((a,b)=>a-b);
  assert.equal(sorted.length+rejected.length,queries.length);
  const pct=p=>sorted[Math.ceil(p*sorted.length)-1]??null;
  emit({engine,count,phase:round?'concurrency':'warmup',round,concurrency,
    requests:queries.length,successes:sorted.length,http_429:rejected.length,
    http_429_by_type:byType,error_pct:rejected.length*100/queries.length,
    p50_ms:pct(.50),p95_ms:pct(.95),p99_ms:pct(.99),
    successes_s:sorted.length*1000/elapsed,requests_s:queries.length*1000/elapsed,
    elapsed_ms:elapsed,latencies_ms:latencies,rejected});
}

async function sweep(engine,send){
  const queries=Array.from({length:shortQueries?150:1500},(_,i)=>fixture(i));
  const levels=[1,10,25,50,100,150];
  await pass(engine,send,Array.from({length:shortQueries?25:150},(_,i)=>fixture(i+queries.length)),1,0);
  for(let round=1;round<=(shortQueries?1:3);round++){
    for(const level of round===2?levels.toReversed():levels){
      await pass(engine,send,queries,level,round);
    }
  }
}

async function verifyImport(engine,data,phase){
  await withServer(engine,data,async(send,startup_ms)=>{
    assert.equal((await send('POST',catalog+'/_count',{query:{match_all:{}}})).count,count);
    const ids=[first,first+batch-1,first+batch,first+Math.floor(count/2),first+count-1];
    const sample=[...new Set(ids)];
    const {docs}=await send('POST',catalog+'/_mget',{ids:sample.map(String)});
    assert.equal(docs.length,sample.length);
    for(const [i,id] of sample.entries()){
      assert.equal(docs[i]._id,String(id));
      assert.equal(docs[i].found,true);
      assert.deepEqual(docs[i]._source,product(id));
      const hits=(await send('POST',catalog+'/_search',{query:{term:{ean:ean(id)}}})).hits;
      assert.equal(hits.total.value,1);
      assert.equal(hits.hits[0]._id,String(id));
    }
    emit({engine,phase,verification:'restart',startup_ms,count,sample});
  });
}

async function measure(engine,data){
  await withServer(engine,data,async(send,startup_ms)=>{
    emit({engine,phase:'restart',startup_ms});
    if(!concurrent)await serial(engine,send);
    if(concurrent || large)await sweep(engine,send);
    const segments=(await send('GET',catalog+'/_segments')).indices[catalog.slice(1)].shards['0'][0].segments;
    const visible=Object.values(segments).filter(s=>s.search);
    assert.equal(visible.reduce((sum,s)=>sum+s.num_docs,0),count);
    emit({engine,phase:'searchable',segments:visible.length,segment_bytes:visible.reduce((n,s)=>n+s.size_in_bytes,0)});
  });
}

function checkGenerator(){
  assert.equal(maximum%batch,0);
  assert.equal(batch%100,0);
  assert.equal(ean(0),'0000000001007');
  assert.equal(ean(maximum-1),fifty?'0000500000999':'0000100000993');
  assert.throws(()=>ean(-1));
  assert.throws(()=>ean(maximum));
  const checked=new Set();
  for(let i=0;i<maximum;i+=batch){
    for(const id of [i,i+batch-1]){
      const code=ean(id);
      assert.match(code,/^\d{13}$/);
      assert.equal(Number(code.slice(0,12)),id+100);
      let sum=0;
      for(let pos=12;pos>=0;pos--)sum+=Number(code[pos])*(pos%2?3:1);
      assert.equal(sum%10,0);
      assert.ok(!checked.has(code));
      checked.add(code);
    }
  }
  assert.equal(Buffer.byteLength(payloadFor(maximum-batch)),maxBatchBytes);
  const deciles=new Set(),ids=new Set();
  for(let i=0;i<1650;i++){
    const id=queryId(i);
    assert.ok(Number.isSafeInteger(id) && id>=first && id<first+count && !ids.has(id));
    ids.add(id);
    if(i<500)deciles.add(Math.floor((id-first)*10/count));
    const series=Math.floor(id/100)*100;
    const matches=Array.from({length:100},(_,j)=>product(series+j));
    const item=product(id);
    assert.equal(matches.filter(r=>r.size===item.size && r.color===item.color).length,1);
    assert.equal(matches.filter(r=>r.size===item.size && r.price<11000).length,5);
    assert.equal(matches.filter(r=>r.color===item.color).length,10);
  }
  assert.equal(deciles.size,10);
  if(fifty){
    assert.equal(Buffer.byteLength(payloadFor(10_000_000-batch)),618000);
    assert.equal(Buffer.byteLength(payloadFor(10_000_000)),maxBatchBytes);
    for(const bad of [[],['--run','--check'],['--run','--smoke']]){
      assert.equal(validFifty(bad),false);
    }
  }
  emit({phase:'generator',products:maximum,batch,batches:maximum/batch,
    sampled_codes:checked.size,query_ids:ids.size,first_id:first,documents:count});
}

function serverSeconds(){
  const raw=execFileSync('/bin/ps',['-o','time=','-p',String(active.pid)],{
    timeout:3000,maxBuffer:16384,encoding:'utf8',env:{LC_ALL:'C'}}).trim();
  assert.match(raw,/^(?:\d+:)?\d+:\d+(?:\.\d+)?$/);
  return raw.split(':').reduce((seconds,part)=>60*seconds+Number(part),0);
}
async function runMixed(){
  const {mixedPass}=await import('./mixed.mjs');
  for(let round=1;round<=3;round++){
    for(const engine of round===2?['opensearch','rustsearch']:['rustsearch','opensearch']){
      minHostPct=100;peakServer=peakClient=0;
      const data=join(root,engine+'-'+round);
      mkdirSync(data);
      await withServer(engine,data,async(send,startup_ms,version)=>{
        emit({phase:'startup',engine,round,version,startup_ms});
        const digest=await mixedPass({engine,round,smoke,send,catalog,ean,emit,cpu:serverSeconds,
          guard:()=>{guard();memoryGuard()}});
        expectedHash??=digest;
        assert.equal(digest,expectedHash);
        memoryGuard();
      });
      emit({phase:'resources',engine,round,minHostPct,peakServer,peakClient,stopped_data_bytes:bytes(data)});
      rmSync(data,{recursive:true});
    }
  }
}

if(checkOnly)checkGenerator();
else try{
  if(large)checkGenerator();
  if(isolated)emit({phase:'isolation',size,count,dataLimit,rssLimit,cpuLimit:fourCpu?4:2,rayonThreads:fourCpu?4:1});
  prepare();
  if(mixed)await runMixed();
  else for(const engine of ['rustsearch','opensearch']){
    minHostPct=100;peakServer=peakClient=0;
    peakGroup=peakData=0;
    for(const phase of refreshAB?['each','final']:concurrent?['import']:['import','rebuild']){
      const data=join(root,engine+'-'+phase);
      mkdirSync(data);
      await populate(engine,data,phase);
      if(refreshAB)await verifyImport(engine,data,phase);
      else if(phase==='import')await measure(engine,data);
      rmSync(data,{recursive:true});
    }
    if(large)emit({engine,phase:'memory_samples',minHostPct,peakServer,peakClient,peakData,...(isolated?{peakGroup}:{})});
  }
}finally{
  rmSync(root,{recursive:true,force:true});
}
