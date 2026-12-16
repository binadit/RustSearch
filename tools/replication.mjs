// Compare published snapshot IDs on two explicitly trusted loopback ports.
import {setTimeout as delay} from 'node:timers/promises';
import {credential,readMonitor} from './monitor-http.mjs';
import {parseResponse} from './export-json.mjs';

function check(ok){if(!ok)throw new Error()}
function reader(port,token,role){
  return ()=>readMonitor(port,token,'/_rustsearch/replication',bytes=>{
    const v=parseResponse(bytes,1,16);
    check(v.role===role && typeof v.error==='boolean' && typeof v.generation==='string'
      && /^rs[123]-[A-Za-z0-9]{20}$/.test(v.generation));
    return v;
  });
}
async function compare(primary,replica){
  let previous;
  for(let i=0;i<2;i++){
    const first=await primary(), sample=await replica(), last=await primary();
    if(first.error || sample.error || last.error)return 'error';
    if(first.generation===last.generation){
      if(first.generation===sample.generation)return 'matched';
      if(previous?.primary===first.generation && previous.replica===sample.generation)return 'mismatch';
      previous={primary:first.generation,replica:sample.generation};
    }
    if(i===0)await delay(1500);
  }
  return 'changing';
}

try{
  const args=process.argv.slice(2);
  const [p,pfile,r,rfile]=args;
  check(Number(process.versions.node.split('.')[0])>=22 && args.length===4 && p!==r);
  for(const port of [p,r])check(/^[1-9]\d{0,4}$/.test(port) && Number(port)<=65535);
  const a=credential(pfile), b=credential(rfile);
  check(a!==b);
  const state=await compare(reader(p,a,'primary'),reader(r,b,'replica'));
  process.stdout.write('rustsearch_replication_sample{state="'+state+'"} 1\n');
  process.exitCode={matched:0,mismatch:2,changing:3,error:4}[state];
}catch{
  process.stderr.write('Replication monitoring failed.\n');
  process.exitCode=1;
}
