import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {once} from 'node:events';
import {mkdtempSync,rmSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {createInterface} from 'node:readline';
export async function withReader(binary,index,run,grant='read:'+index){
  assert.match(index,/^[a-z][a-z0-9_-]{0,63}$/);
  assert.ok(!process.env.NODE_DEBUG && !process.env.NODE_DEBUG_NATIVE);
  const dir=mkdtempSync(join(tmpdir(),'private-reader-'));
  const admin=randomBytes(32).toString('hex'), reader=randomBytes(32).toString('hex');
  try{
    const grants=join(dir,'grants');
    writeFileSync(grants,admin+' admin\n'+reader+' '+grant+'\n',{mode:0o600});
    const cli=spawn(binary,['--data',join(dir,'data'),'--auth-file',grants,'--bind','127.0.0.1:0'],
      {stdio:['ignore','pipe','ignore'],timeout:600000,killSignal:'SIGKILL'});
    const closed=once(cli,'close');
    try{
      const lines=createInterface({input:cli.stdout});
      const [line]=await once(lines,'line',{signal:AbortSignal.timeout(60000)});
      lines.close();
      const base=/^RustSearch listening on (http:\/\/127\.0\.0\.1:\d+)$/.exec(line)?.[1];
      assert.ok(base);
      async function send(key,method,path,body,raw=false){
        const res=await fetch(base+path,{method,body:typeof body==='string'?body:JSON.stringify(body),redirect:'error',
          signal:AbortSignal.timeout(30000),headers:{authorization:'Bearer '+key,'content-type':typeof body==='string'?'application/x-ndjson':'application/json'}});
        return {status:res.status,body:res.ok?(raw?new Uint8Array(await res.arrayBuffer()):await res.json()):null};
      }
      await run({admin,reader,send});
    }finally{cli.kill();await closed}
  }finally{rmSync(dir,{recursive:true,force:true})}
}
