// Fixed GET requests against two trusted, quiescent loopback endpoints.
// Do not forward source credentials to the target or retain document bodies.
import {request} from 'node:http';
import {inventory,exactKeys,compareDecision} from './access-scope.mjs';
import {authenticatedSource} from './export-auth.mjs';
import {parseResponse} from './export-json.mjs';

const deadline=performance.now()+120000;
let remaining=32*1024*1024;
function check(value) { if (!value) throw new Error(); }
function object(v) { return v && Object.getPrototypeOf(v)===Object.prototype; }

function probe(send,port,index,id,challenge=false) {
  const timeout=Math.min(10000,Math.floor(deadline-performance.now()));
  check(timeout>0);
  const path='/'+index+(id?'/_doc/'+id:'/_mapping');
  return new Promise((resolve,reject)=>{
    const req=send({hostname:'127.0.0.1',agent:false,port,method:'GET',path,
      headers:{accept:'application/json'},signal:AbortSignal.timeout(timeout)},res=>{
      const fail=()=>{ reject(new Error()); res.destroy(); };
      res.on('error',reject);
      if (challenge) {
        if (res.statusCode!==401 || res.headers['www-authenticate']!=='Bearer') return fail();
        resolve();
        res.destroy();
        return;
      }
      if (res.statusCode===403) {
        resolve(false);
        res.destroy();
        return;
      }
      if (res.statusCode!==200 || res.headers['content-encoding']) return fail();
      const chunks=[];
      let size=0;
      res.on('data',chunk=>{
        size+=chunk.length;
        remaining-=chunk.length;
        if (size>1048576 || remaining<0) return fail();
        chunks.push(chunk);
      });
      res.on('end',()=>{
        try {
          check(res.complete);
          const data=parseResponse(Buffer.concat(chunks),48,131072);
          if (id) {
            check(object(data) && !Object.hasOwn(data,'error') && data._index===index &&
              data._id===id && data.found===true && object(data._source));
          } else {
            exactKeys(data,[index]);
            exactKeys(data[index],['mappings']);
            check(object(data[index].mappings));
          }
          resolve(true);
        } catch { reject(new Error()); }
      });
    });
    req.on('error',reject).end();
  });
}

function counters() { return {allowed:0,denied:0,gained:0,lost:0}; }
async function compare(sourcePort,targetPort,config,scope) {
  check(process.argv.length===6 && !process.env.NODE_DEBUG);
  for (const port of [sourcePort,targetPort]) check(/^[1-9]\d{0,4}$/.test(port) && Number(port)<=65535);
  check(sourcePort!==targetPort);
  const token=process.env.RUSTSEARCH_TOKEN;
  check(typeof token==='string' && /^[a-f0-9]{64}$/.test(token));
  const source=authenticatedSource(config);
  const target=(options,callback)=>request({...options,
    headers:{...options.headers,authorization:'Bearer '+token}},callback);
  const data=inventory(scope,true);
  exactKeys(data,['index','ids']);
  const {index,ids}=data;
  check(typeof index==='string' && index!=='healthz' && /^[a-z0-9][a-z0-9_.-]{0,127}$/.test(index));
  check(Array.isArray(ids) && ids.length>0 && ids.length<=64 && new Set(ids).size===ids.length);
  for (const id of ids) check(typeof id==='string' && /^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$/.test(id));

  // Refuse an unauthenticated target before disclosing a bearer token.
  await probe(request,targetPort,index,null,true);
  const result={mapping:counters(),documents:counters()};
  for (const id of [null,...ids]) {
    const before=await probe(source,sourcePort,index,id);
    const after=await probe(target,targetPort,index,id);
    const counts=id?result.documents:result.mapping;
    compareDecision(counts,before,after);
    if (before===after) counts[before?'allowed':'denied']++;
  }
  check(performance.now()<deadline);
  process.stdout.write(JSON.stringify(result)+'\n');
  if (Object.values(result).some(v=>v.gained || v.lost)) process.exitCode=2;
}
try { await compare(...process.argv.slice(2)); }
catch {
  process.stderr.write('Read comparison incomplete\n');
  process.exitCode=1;
}
