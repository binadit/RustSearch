// Feed two successive real exports to an isolated local target.
import assert from 'node:assert/strict';
import {execFile, spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {once} from 'node:events';
import {writeFileSync} from 'node:fs';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {fileURLToPath} from 'node:url';
import {promisify} from 'node:util';

export async function transfer(dir) {
  const root=fileURLToPath(new URL('../',import.meta.url));
  const binary=resolve(process.env.CARGO_TARGET_DIR||join(root,'target'),'debug/rustsearch');
  const keys=join(dir,'keys'), mapping=join(dir,'mapping');
  const admin=randomBytes(32).toString('hex'), reader=randomBytes(32).toString('hex');
  writeFileSync(keys,admin+' admin\n'+reader+' read:inventory\n',{mode:0o600});
  writeFileSync(mapping,JSON.stringify({mappings:{properties:{
    low:{type:'long'},high:{type:'long'},text:{type:'keyword'}
  }}}));
  const run=async (tool,args,token,expected=0)=>{
    let result;
    try {
      result=await promisify(execFile)(process.execPath,[join(root,'tools',tool+'.mjs'),...args],{
        timeout:60000,env:token?{RUSTSEARCH_TOKEN:token}:{}
      });
      assert.equal(expected,0);
    } catch (e) {
      assert.equal(e.code,expected,tool+' unexpected failure');
      result=e;
    }
    for (const stream of [result.stdout,result.stderr]) {
      assert.ok(!stream.includes(reader) && !stream.includes(admin) && !stream.includes('café'));
    }
    return result.stdout;
  };
  const cli=spawn(binary,['--data',join(dir,'target-db'),'--bind','127.0.0.1:0','--auth-file',keys],
    {stdio:['ignore','pipe','ignore']});
  try {
    const lines=createInterface({input:cli.stdout});
    const [line]=await once(lines,'line',{signal:AbortSignal.timeout(10000)});
    lines.close();
    assert.match(line,/^RustSearch listening on http:\/\/127\.0\.0\.1:[0-9]+$/);
    const port=line.split(':').at(-1);
    const first=join(dir,'verified'), second=join(dir,'after'), bulk=join(dir,'bulk.ndjson');
    const converted=JSON.parse(await run('convert-export',[first,bulk]));
    assert.equal(converted.count,258);
    await run('import',[port,'inventory',bulk,mapping,join(dir,'checkpoint.sqlite')],admin);
    const verify=(path,code)=>run('verify-export',[port,'inventory',path],reader,code);
    await verify(first,0);
    await verify(second,2);
    await verify(first,0);
    console.log('Real source export, local import, drift detection and unchanged target verified');
  } finally {
    if (cli.exitCode===null && cli.signalCode===null) {
      const stopped=once(cli,'exit',{signal:AbortSignal.timeout(10000)});
      cli.kill('SIGTERM');
      await stopped;
    }
  }
}
