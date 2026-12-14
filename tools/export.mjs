// Read a single local OpenSearch PIT. No redirects or document writes.
import {parseResponse} from './export-json.mjs';
import {createHash,randomUUID} from 'node:crypto';
import {closeSync,fsyncSync,linkSync,lstatSync,openSync,unlinkSync,writeFileSync} from 'node:fs';
import {request as plain} from 'node:http';
import {authenticatedSource} from './export-auth.mjs';
import {dirname,join} from 'node:path';

const MiB=1024*1024;
const pageSize=128;
const deadline=performance.now()+120000;
function check(value) { if (!value) throw new Error(); }
function object(v) { return v && typeof v==='object' && !Array.isArray(v) && !JSON.isRawJSON(v); }
function number(v) {
  check(JSON.isRawJSON(v) && /^(0|[1-9]\d{0,8})$/.test(v.rawJSON));
  return Number(v.rawJSON);
}

function call(request,port,method,path,body,closing=false) {
  const timeout=closing?5000:Math.min(15000,Math.floor(deadline-performance.now()));
  check(timeout>0);
  const payload=body?JSON.stringify(body):'';
  return new Promise((resolve,reject)=>{
    const req=request({hostname:'127.0.0.1',port,method,path,agent:false,
      signal:AbortSignal.timeout(timeout),headers:{'content-type':'application/json',
        'content-length':Buffer.byteLength(payload)}},res=>{
      const chunks=[];
      let length=0;
      res.on('error',reject);
      if (res.statusCode!==200 || res.headers['content-encoding']) {
        res.destroy();
        reject(new Error());
        return;
      }
      res.on('data',chunk=>{
        length+=chunk.length;
        if (length>8*MiB) { res.destroy(); reject(new Error()); return; }
        chunks.push(chunk);
      });
      res.on('end',()=>{
        try {
          check(res.complete);
          const data=parseResponse(Buffer.concat(chunks),48,131072,(_key,v,ctx)=>
            typeof v==='number'?JSON.rawJSON(ctx.source):v);
          check(object(data) && !Object.hasOwn(data,'error'));
          resolve(data);
        } catch { reject(new Error()); }
      });
    });
    req.on('error',reject).end(payload);
  });
}

function shards(status) {
  const total=number(status.total);
  check(total>0 && number(status.successful)===total && number(status.failed)===0);
  return total;
}
function pitId(id) {
  check(typeof id==='string' && id.length>0 && id.length<=65536 && id!=='_all' && /^[a-zA-Z0-9_+=\/-]+$/.test(id));
  return id;
}
async function scan(request,port,index,write) {
  const mapping=await call(request,port,'GET','/'+index+'/_mapping');
  check(Object.keys(mapping).length===1 && Object.hasOwn(mapping,index));
  const spec=mapping[index].mappings;
  check(object(spec) && !Object.hasOwn(spec,'_source'));
  const opened=await call(request,port,'POST','/'+index+'/_search/point_in_time?keep_alive=30s');
  let id=pitId(opened.pit_id);
  const digest=createHash('sha256');
  let count=0,total,last;
  try {
    const expected=shards(opened._shards);
    for (let pages=0;;pages++) {
      check(pages<783);
      const page=await call(request,port,'POST','/_search',{pit:{id,keep_alive:'30s'},query:{match_all:{}},
        size:pageSize,sort:[{_id:'asc'}],track_total_hits:true,_source:true,search_after:last?[last]:undefined});
      if (Object.hasOwn(page,'pit_id')) id=pitId(page.pit_id);
      check(page.timed_out===false && !page.terminated_early && shards(page._shards)===expected);
      const n=number(page.hits.total.value);
      total??=n;
      check(page.hits.total.relation==='eq' && n===total && total<=100000);
      const hits=page.hits.hits;
      check(Array.isArray(hits) && hits.length<=pageSize && count+hits.length<=total);
      if (!hits.length) break;
      for (const hit of hits) {
        const key=hit._id;
        check(hit._index===index && typeof key==='string' && /^[A-Za-z0-9][A-Za-z0-9._:-]{0,511}$/.test(key));
        check((!last || key>last) && Array.isArray(hit.sort) && hit.sort.length===1 && hit.sort[0]===key);
        check(object(hit._source));
        const source=JSON.stringify(hit._source);
        const sha256=createHash('sha256').update(source).digest('hex');
        const line=`{"_id":${JSON.stringify(key)},"_source":${source},"sha256":"${sha256}"}\n`;
        write(line);
        digest.update(line);
        last=key;
        count++;
      }
    }
    check(count===total);
  } finally {
    const closed=await call(request,port,'DELETE','/_search/point_in_time',{pit_id:[id]},true);
    check(Array.isArray(closed.pits) && closed.pits.length===1 && closed.pits[0].successful===true &&
      closed.pits[0].pit_id===id);
  }
  return {format:'rustsearch-export-v1',count,sha256:digest.digest('hex')};
}

async function run(port,index,target,mode,config) {
  check(process.argv.length===5 || (process.argv.length===7 && mode==='--https'));
  const request=mode==='--https'?authenticatedSource(config):plain;
  check(/^[1-9]\d{0,4}$/.test(port) && Number(port)<=65535);
  check(/^[a-z0-9][a-z0-9_-]{0,127}$/.test(index) && typeof JSON.rawJSON==='function');
  check(target && !lstatSync(target,{throwIfNoEntry:false}));
  const temp=join(dirname(target),'.export-'+randomUUID());
  let fd=openSync(temp,'wx',0o600);
  try {
    let size=0;
    function write(line) {
      const length=Buffer.byteLength(line);
      size+=length;
      check(length<=MiB && size<=256*MiB);
      writeFileSync(fd,line);
    }
    const manifest=JSON.stringify(await scan(request,Number(port),index,write))+'\n';
    check(performance.now()<deadline);
    write(manifest);
    fsyncSync(fd);
    closeSync(fd);
    fd=undefined;
    // Publish a complete file exclusively. A racing creator always wins.
    linkSync(temp,target);
    process.stdout.write(manifest);
  } finally {
    try { if (fd!==undefined) closeSync(fd); }
    finally { unlinkSync(temp); }
  }
}

try { await run(...process.argv.slice(2)); }
catch {
  process.stderr.write('Export failed. Check source, limits and output location.\n');
  process.exitCode=1;
}
