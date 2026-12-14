// One local scrape or a bounded two-sample comparison. No listening socket.
import {constants,openSync,fstatSync,readSync,closeSync} from 'node:fs';
import {request} from 'node:http';
import {setTimeout as delay} from 'node:timers/promises';
import {parseResponse} from './export-json.mjs';

const reasons=['nonqueueable','queue_full','timeout'];
function check(ok){if(!ok)throw new Error()}

function credential(file){
  check(constants.O_NOFOLLOW && constants.O_NONBLOCK && !process.env.NODE_DEBUG && !process.env.NODE_DEBUG_NATIVE);
  const fd=openSync(file,constants.O_RDONLY|constants.O_NOFOLLOW|constants.O_NONBLOCK);
  try{
    const before=fstatSync(fd,{bigint:true});
    check(before.isFile() && before.uid===BigInt(process.getuid()) && before.nlink===1n
      && (before.mode&0o7777n)===0o600n && [64n,65n].includes(before.size));
    const raw=Buffer.alloc(66);
    const n=readSync(fd,raw,0,raw.length,null);
    const after=fstatSync(fd,{bigint:true});
    check(BigInt(n)===before.size && after.size===before.size && after.ctimeNs===before.ctimeNs);
    const text=raw.toString('latin1',0,n);
    check(/^[0-9a-f]{64}\n?$/.test(text));
    return text.slice(0,64);
  }finally{closeSync(fd)}
}

function validate(bytes){
  const v=parseResponse(bytes,2,64,(_key,value,ctx)=>{
    if(typeof value!=='number')return value;
    check(/^(0|[1-9]\d{0,19})$/.test(ctx.source));
    const n=BigInt(ctx.source);
    check(n<(1n<<64n));
    return n;
  });
  const integer=x=>typeof x==='bigint';
  check(integer(v.worker_limit) && v.worker_limit>0n && integer(v.workers_in_use) && v.workers_in_use<=v.worker_limit);
  check(integer(v.queue_limit) && integer(v.waiting) && v.waiting<=v.queue_limit);
  check(integer(v.wait_timeout_ms) && v.wait_timeout_ms>0n && v.wait_timeout_ms<=4294967295n);
  check(reasons.every(reason=>integer(v.rejected[reason])));
  return v;
}

function read(port,token){
  return new Promise((resolve,reject)=>{
    const req=request({hostname:'127.0.0.1',port,agent:false,path:'/_rustsearch/admission',
      method:'GET',headers:{authorization:'Bearer '+token,accept:'application/json'},
      signal:AbortSignal.timeout(3000),maxHeaderSize:8192},res=>{
      const fail=()=>{res.destroy();reject(new Error())};
      res.on('error',reject);
      if(res.statusCode!==200 || res.headers['content-encoding']
        || res.headers['content-type']?.split(';')[0].trim().toLowerCase()!=='application/json')return fail();
      const parts=[];
      let length=0;
      res.on('data',part=>{
        length+=part.length;
        if(length>4096)return fail();
        parts.push(part);
      });
      res.on('end',()=>{
        try{check(res.complete);resolve(validate(Buffer.concat(parts)))}
        catch{reject(new Error())}
      });
    });
    req.on('error',reject).end();
  });
}

function render(current,previous){
  const lines=[];
  function gauge(name,value){
    const metric='rustsearch_admission_'+name;
    lines.push('# TYPE '+metric+' gauge',metric+' '+value);
  }
  for(const name of ['worker_limit','workers_in_use','queue_limit','waiting'])gauge(name,current[name]);
  gauge('wait_timeout_seconds',Number(current.wait_timeout_ms)/1000);
  lines.push('# TYPE rustsearch_admission_rejected_total counter');
  for(const reason of reasons){
    lines.push('rustsearch_admission_rejected_total{reason="'+reason+'"} '+current.rejected[reason]);
  }
  let increased=false;
  if(previous){
    // A decrease in any counter suggests a new catalogue. All three start at zero.
    const reset=reasons.some(r=>current.rejected[r]<previous.rejected[r]);
    increased=reasons.some(r=>current.rejected[r]>(reset?0n:previous.rejected[r]));
    gauge('reset_detected',Number(reset));
    gauge('rejections_increased',Number(increased));
  }
  process.stdout.write(lines.join('\n')+'\n');
  if(increased){
    process.stderr.write('Warning: new admission rejections detected.\n');
    process.exitCode=2;
  }
}

try{
  const args=process.argv.slice(2);
  const [port,file,flag,ms]=args;
  check(Number(process.versions.node.split('.')[0])>=22);
  check(/^[1-9]\d{0,4}$/.test(port) && Number(port)<=65535);
  check(args.length===2 || (args.length===4 && flag==='--compare-ms'
    && /^[1-9]\d{2,4}$/.test(ms) && Number(ms)<=30000));
  const token=credential(file);
  const first=await read(port,token);
  if(ms){
    await delay(Number(ms));
    render(await read(port,token),first);
  }else render(first);
}catch{
  process.stderr.write('Admission monitoring failed.\n');
  process.exitCode=1;
}
