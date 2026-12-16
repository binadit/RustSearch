// One local scrape or a bounded two-sample comparison. No listening socket.
import {credential,readMonitor} from './monitor-http.mjs';
import {setTimeout as delay} from 'node:timers/promises';
import {parseResponse} from './export-json.mjs';

const reasons=['nonqueueable','queue_full','timeout'];
function check(ok){if(!ok)throw new Error()}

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
  if(Object.hasOwn(v,'indexing_body_bytes') || Object.hasOwn(v,'indexing_body_peak_bytes')){
    check(integer(v.indexing_body_bytes) && integer(v.indexing_body_peak_bytes) &&
      v.indexing_body_bytes<=v.indexing_body_peak_bytes);
  }
  check(reasons.every(reason=>integer(v.rejected[reason])));
  return v;
}

function read(port,token){
  return readMonitor(port,token,'/_rustsearch/admission',validate);
}

function render(current,previous){
  const lines=[];
  function gauge(name,value){
    const metric='rustsearch_admission_'+name;
    lines.push('# TYPE '+metric+' gauge',metric+' '+value);
  }
  for(const name of ['worker_limit','workers_in_use','queue_limit','waiting'])gauge(name,current[name]);
  if(Object.hasOwn(current,'indexing_body_bytes')){
    gauge('indexing_body_bytes',current.indexing_body_bytes);
    gauge('indexing_body_peak_bytes',current.indexing_body_peak_bytes);
  }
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
  gauge('observed_seconds',Math.floor(Date.now()/1000));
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
