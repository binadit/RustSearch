// Fixed local HTTPS requests. Keep raw index metadata in memory only.
import {assessInventory} from './assess.mjs';
import {authenticatedSource} from './export-auth.mjs';
import {parseResponse} from './export-json.mjs';

function check(value) { if (!value) throw new Error(); }
function object(v) { return v && typeof v==='object' && !Array.isArray(v); }
function only(v,key) {
  check(object(v) && Object.keys(v).length===1 && Object.hasOwn(v,key));
  return v[key];
}

function section(request,port,index,route,key) {
  return new Promise((resolve,reject)=>{
    const req=request({method:'GET',path:'/'+index+'/'+route,port,
      signal:AbortSignal.timeout(10000),headers:{accept:'application/json'}},res=>{
      res.on('error',reject);
      if (res.statusCode===403) {
        resolve(undefined);
        res.destroy();
        return;
      }
      const fail=()=>{ reject(new Error()); res.destroy(); };
      if (res.statusCode!==200 || res.headers['content-encoding']) return fail();
      let size=0;
      const chunks=[];
      res.on('data',chunk=>{
        size+=chunk.length;
        if (size>1048576) return fail();
        chunks.push(chunk);
      });
      res.on('end',()=>{
        try {
          check(res.complete);
          const data=parseResponse(Buffer.concat(chunks),48,131072);
          const result=only(only(data,index),key);
          check(object(result));
          resolve(result);
        } catch { reject(new Error()); }
      });
    });
    req.on('error',reject).end();
  });
}

async function run(port,index,config) {
  check(process.argv.length===5 && /^[1-9]\d{0,4}$/.test(port) && Number(port)<=65535);
  check(/^[a-z0-9][a-z0-9_.-]{0,127}$/.test(index));
  const request=authenticatedSource(config);
  const mappings=await section(request,Number(port),index,'_mapping','mappings');
  const settings=await section(request,Number(port),index,'_settings','settings');
  // At least one successful response must confirm the physical index name.
  check(mappings || settings);
  // Undefined properties disappear from the inventory. Missing evidence
  // is never translated into an observed empty object or empty array.
  const input=JSON.stringify({indices:{[index]:{mappings,settings}}});
  const report=assessInventory(input);
  report.coverage={
    mappings:mappings?'inspected':'unknown_forbidden',
    settings:settings?'inspected':'unknown_forbidden'
  };
  const out=JSON.stringify(report)+'\n';
  check(Buffer.byteLength(out)<=256*1024);
  process.stdout.write(out);
  if (!mappings || !settings) process.exitCode=2;
}
try { await run(...process.argv.slice(2)); }
catch {
  process.stderr.write('Source metadata assessment unavailable\n');
  process.exitCode=1;
}
