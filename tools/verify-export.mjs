// Offline reconciliation against a trusted, quiescent local RustSearch CLI.
import {parseResponse} from './export-json.mjs';
import {createHash} from 'node:crypto';
import {request} from 'node:http';
import {isDeepStrictEqual} from 'node:util';
import {records} from './export-records.mjs';

const MiB=1024*1024;
const deadline=performance.now()+120000;
function check(ok) { if (!ok) throw new Error(); }
function object(v) { return v && Object.getPrototypeOf(v)===Object.prototype; }

// Keep a separate type so no JSON string or object compares equal to a
// number. Normalize decimal spelling without passing through binary64.
class Decimal {
  constructor(token) {
    check(token.length<=1024);
    const [,sign,whole,frac='',exp='0']=/^(-?)(\d+)(?:\.(\d+))?(?:[eE]([+-]?\d+))?$/.exec(token);
    check(exp.length<=7);
    const digits=(whole+frac).replace(/^0+/,'');
    let end=digits.length;
    while (end && digits[end-1]==='0') end--;
    this.value=end?sign+digits.slice(0,end)+'e'+(Number(exp)-frac.length+digits.length-end):'0';
  }
}
function exact(_key,v,ctx) { return typeof v==='number'?new Decimal(ctx.source):v; }

function reader(port,index,token) {
  let total=0;
  return ids=>{
    const timeout=Math.min(10000,Math.floor(deadline-performance.now()));
    check(timeout>0);
    const body=ids?JSON.stringify({ids}):'';
    const path='/'+index+(ids?'/_mget':'/_stats/docs');
    return new Promise((resolve,reject)=>{
      const req=request({hostname:'127.0.0.1',port,agent:false,path,method:ids?'POST':'GET',
        signal:AbortSignal.timeout(timeout),headers:{authorization:'Bearer '+token,
          'content-type':'application/json','content-length':Buffer.byteLength(body)}},res=>{
        const chunks=[];
        let size=0;
        res.on('error',reject);
        if (res.statusCode!==200 || res.headers['content-encoding']) {
          res.destroy();
          reject(new Error());
          return;
        }
        res.on('data',chunk=>{
          size+=chunk.length;
          total+=chunk.length;
          if (size>4*MiB || total>512*MiB) { res.destroy(); reject(new Error()); return; }
          chunks.push(chunk);
        });
        res.on('end',()=>{
          try {
            check(res.complete);
            const value=parseResponse(Buffer.concat(chunks),64,262144,ids?exact:undefined);
            check(object(value) && !Object.hasOwn(value,'error'));
            resolve(value);
          } catch { reject(new Error()); }
        });
      });
      req.on('error',reject).end(body);
    });
  };
}

async function liveCount(read,index) {
  const {_shards,indices,_all}=await read();
  check(_shards.total===1 && _shards.successful===1 && _shards.failed===0);
  check(object(indices) && Object.keys(indices).length===1 && Object.hasOwn(indices,index));
  const n=indices[index].total.docs.count;
  check(Number.isSafeInteger(n) && n>=0 && indices[index].primaries.docs.count===n &&
    _all.total.docs.count===n && _all.primaries.docs.count===n);
  return n;
}

// First exhaust the verifier locally. Repeat the ordered ID and source
// digest during comparison to detect a substituted export between passes.
function* batches(file,digest) {
  let batch=[], bytes=0;
  for (const record of records(file)) {
    check(performance.now()<deadline);
    digest.update(record.id).update('\n').update(record.sha256);
    const size=Buffer.byteLength(record.source);
    if (batch.length===64 || bytes+size>MiB) {
      yield batch;
      batch=[];
      bytes=0;
    }
    batch.push(record);
    bytes+=size;
  }
  if (batch.length) yield batch;
}

async function verify(port,index,file) {
  const token=process.env.RUSTSEARCH_TOKEN;
  check(process.argv.length===5 && /^[1-9]\d{0,4}$/.test(port) && Number(port)<=65535);
  check(index!=='healthz' && /^[a-z0-9][a-z0-9_.-]{0,127}$/.test(index) && /^[a-f0-9]{64}$/.test(token));
  const first=createHash('sha256'), second=createHash('sha256');
  let expected=0;
  for (const batch of batches(file,first)) expected+=batch.length;
  const read=reader(Number(port),index,token);
  const target=await liveCount(read,index);
  let unchanged=0,changed=0,missing=0;
  for (const batch of batches(file,second)) {
    const {docs}=await read(batch.map(record=>record.id));
    check(Array.isArray(docs) && docs.length===batch.length);
    for (const [i,doc] of docs.entries()) {
      check(object(doc) && !Object.hasOwn(doc,'error') && doc._index===index && doc._id===batch[i].id);
      if (doc.found===false) {
        check(!Object.hasOwn(doc,'_source'));
        missing++;
      } else {
        check(doc.found===true && object(doc._source));
        if (isDeepStrictEqual(JSON.parse(batch[i].source,exact),doc._source)) unchanged++;
        else changed++;
      }
    }
  }
  check(first.digest('hex')===second.digest('hex') && expected===unchanged+changed+missing);
  check(await liveCount(read,index)===target && performance.now()<deadline);
  const extra=target-unchanged-changed;
  check(extra>=0);
  return {expected,target,unchanged,changed,missing,extra};
}

try {
  const result=await verify(...process.argv.slice(2));
  process.stdout.write(JSON.stringify(result)+'\n');
  if (result.changed || result.missing || result.extra) process.exitCode=2;
} catch {
  process.stderr.write('Export verification incomplete\n');
  process.exitCode=1;
}
