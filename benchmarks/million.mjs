// Local, sequential and disposable. No URL argument and no external catalogue.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {createHash,randomUUID} from 'node:crypto';
import {once} from 'node:events';
import {closeSync,cpSync,existsSync,lstatSync,mkdirSync,mkdtempSync,openSync,readFileSync,readdirSync,rmSync,statfsSync,writeFileSync} from 'node:fs';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {setTimeout as delay} from 'node:timers/promises';

const dist=process.env.OPENSEARCH_DIST;
const java=process.env.OPENSEARCH_JAVA_HOME;
assert.ok(dist && java && existsSync(join(dist,'lib','opensearch-3.9.0.jar')) && existsSync(join(java,'bin','java')),
  'Set OPENSEARCH_DIST to a trusted OpenSearch 3.9.0 archive installation and OPENSEARCH_JAVA_HOME to JDK 21');
const binary=resolve('target/release/rustsearch');
assert.ok(existsSync(binary),'Build RustSearch in release mode first');
const args=process.argv.slice(2);
const concurrent=args[0]==='--concurrency';
const size=concurrent?args[1]:args[0];
assert.ok(concurrent
  ? args.length===2 && ['--smoke','100000','1000000'].includes(size)
  : args.length===0 || (args.length===1 && size==='--smoke'),
  'Usage: node benchmarks/million.mjs [--smoke | --concurrency {--smoke|100000|1000000}]');
const smoke=size==='--smoke';
const count=smoke?10000:concurrent?Number(size):1_000_000;
class Rejected extends Error {}
const batch=5000;
const gib=1024**3;
const root=mkdtempSync(join(tmpdir(),'million-'));
const cluster='million-'+randomUUID();
const catalog='/products-'+randomUUID();
const emit=row=>console.log(JSON.stringify(row));
const osHome=join(root,'opensearch');
let active,aborted=false;
for(const signal of ['SIGINT','SIGTERM'])process.on(signal,()=>{aborted=true;active?.kill('SIGTERM')});

function guard(){
  assert.ok(!aborted,'benchmark interrupted');
  const {blocks,bavail,bsize}=statfsSync(root);
  assert.ok((bavail-blocks*0.10)*bsize>25*gib,'less than 25 GiB headroom before 90% usage');
}
function bytes(dir){
  let total=0;
  for(const entry of readdirSync(dir,{withFileTypes:true})){
    const path=join(dir,entry.name);
    assert.ok(!entry.isSymbolicLink());
    total+=entry.isDirectory()?bytes(path):lstatSync(path).size;
  }
  assert.ok(total<4*gib,'limit of 4 GiB per data directory reached');
  return total;
}
function prepare(){
  guard();
  mkdirSync(osHome);
  for(const part of ['bin','lib','agent','modules'])cpSync(join(dist,part),join(osHome,part),{recursive:true});
  for(const part of ['config','config/jvm.options.d','logs','plugins','tmp'])mkdirSync(join(osHome,part));
  writeFileSync(join(osHome,'config/jvm.options'),[
    '-Xms1g','-Xmx1g','-XX:+UseG1GC','-XX:ActiveProcessorCount=2',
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
    env:{PATH:'/usr/bin:/bin',HOME:root,TMPDIR:root,RAYON_NUM_THREADS:'1',OPENSEARCH_JAVA_HOME:resolve(java),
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
        // A background merge may unlink a file during this periodic check.
        try{bytes(data)}catch(error){if(error.code!=='ENOENT')throw error}
      }
      const rows=[];
      for(let id=i;id<i+batch;id++){
        rows.push(JSON.stringify({index:{_id:String(id)}}),JSON.stringify(product(id)));
      }
      const payload=rows.join('\n')+'\n';
      hash.update(payload);
      source_bytes+=Buffer.byteLength(payload);
      const before=performance.now();
      const result=await send('POST',catalog+'/_bulk?refresh=true',payload);
      elapsed+=performance.now()-before;
      assert.equal(result.errors,false);
      assert.equal(result.items.length,batch);
      assert.ok(result.items.every(({index},j)=>index.status===201 && index._id===String(i+j)));
      if((i+batch)%100000===0)console.error(engine,phase,i+batch);
    }
    const digest=hash.digest('hex');
    expectedHash??=digest;
    assert.equal(digest,expectedHash);
    assert.equal((await send('POST',catalog+'/_count',{query:{match_all:{}}})).count,count);
    assert.equal((await send('POST',catalog+'/_flush'))._shards.failed,0);
    const build_ms=performance.now()-start;
    emit({engine,version,phase,startup_ms,count,batch,source_bytes,digest,build_ms,bulk_ms:elapsed,documents_s:count*1000/build_ms});
  });
  guard();
  emit({engine,phase,stopped_data_bytes:bytes(data)});
}

const types=['ean','match','filter','sort','facet'];
function fixture(i){
  const id=i*7919%count;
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
    const queries=Array.from({length:smoke?25:500},(_,i)=>fixture(i));
    for(const phase of ['first_pass','warm_1','warm_2','warm_3']){
      guard();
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
  const queries=Array.from({length:smoke?150:1500},(_,i)=>fixture(i));
  const levels=[1,10,25,50,100,150];
  await pass(engine,send,Array.from({length:smoke?25:150},(_,i)=>fixture(i+queries.length)),1,0);
  for(let round=1;round<=(smoke?1:3);round++){
    for(const level of round===2?levels.toReversed():levels){
      await pass(engine,send,queries,level,round);
    }
  }
}

async function measure(engine,data){
  await withServer(engine,data,async(send,startup_ms)=>{
    emit({engine,phase:'restart',startup_ms});
    if(concurrent)await sweep(engine,send);
    else await serial(engine,send);
    const segments=(await send('GET',catalog+'/_segments')).indices[catalog.slice(1)].shards['0'][0].segments;
    const visible=Object.values(segments).filter(s=>s.search);
    assert.equal(visible.reduce((sum,s)=>sum+s.num_docs,0),count);
    emit({engine,phase:'searchable',segments:visible.length,segment_bytes:visible.reduce((n,s)=>n+s.size_in_bytes,0)});
  });
}

try{
  prepare();
  for(const engine of ['rustsearch','opensearch']){
    for(const phase of concurrent?['import']:['import','rebuild']){
      const data=join(root,engine+'-'+phase);
      mkdirSync(data);
      await populate(engine,data,phase);
      if(phase==='import')await measure(engine,data);
      rmSync(data,{recursive:true});
    }
  }
}finally{
  rmSync(root,{recursive:true,force:true});
}
