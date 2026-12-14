// Synthetic export through the real importer into a disposable authenticated CLI.
import assert from 'node:assert/strict';
import {spawn,spawnSync} from 'node:child_process';
import {createHash,randomBytes} from 'node:crypto';
import {once} from 'node:events';
import {mkdtempSync,readFileSync,readdirSync,rmSync,statSync,symlinkSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {fileURLToPath} from 'node:url';

const root=fileURLToPath(new URL('../',import.meta.url));
const binary=resolve(process.env.CARGO_TARGET_DIR||join(root,'target'),'debug/rustsearch');
const dir=mkdtempSync(join(tmpdir(),'convert-'));
const input=join(dir,'inventory'), output=join(dir,'bulk.ndjson');
const token=randomBytes(32).toString('hex');
const hash=data=>createHash('sha256').update(data).digest('hex');
const source=n=>'{"title":"PRIVATE café 🚲","value":'+n+'}';
const row=(id,data)=>'{"_id":"'+id+'","_source":'+data+',"sha256":"'+hash(data)+'"}\n';
const file=(...rows)=>rows.join('')+JSON.stringify({format:'rustsearch-export-v1',count:rows.length,sha256:hash(rows.join(''))})+'\n';
const samples=[['a','9223372036854775807'],['b:01','-9223372036854775808'],['c','9007199254740993']];
const records=samples.map(([id,n])=>row(id,source(n)));
const data=file(...records);

function command(name,args,success=true) {
  const result=spawnSync(process.execPath,[join(root,'tools',name+'.mjs'),...args],
    {encoding:'utf8',timeout:30000,env:{...process.env,RUSTSEARCH_TOKEN:token}});
  for (const stream of [result.stdout,result.stderr]) {
    assert.ok(!stream.includes(token) && !stream.includes('PRIVATE'));
  }
  assert.equal(result.status,success?0:1);
  if (!success) {
    assert.equal(result.stdout,'');
    assert.equal(result.stderr,'Cannot convert migration export\n');
  }
  return result.stdout;
}
let cli;
try {
  for (const bad of [file(),data.slice(0,-1),data.replace('"count":3','"count":2'),
    data.replace('b:01','b:02'),file(records[0].replace('5807','5806')),
    file(records[0],records[0]),file(...records.toReversed()),file(row('x/y',source('1'))),
    file(records[0].replace('"_id":"a",','')),file(row('a','{"n":1,"n":2}'))]) {
    writeFileSync(input,bad);
    command('convert-export',[input,output],false);
    assert.deepEqual(readdirSync(dir),['inventory']);
    assert.equal(readFileSync(input,'utf8'),bad);
  }
  const link=join(dir,'link');
  symlinkSync(input,link);
  writeFileSync(input,data);
  command('convert-export',[link,output],false);
  command('convert-export',[input,link],false);
  assert.equal(readFileSync(input,'utf8'),data);
  const numberPath=join(dir,'lexemes');
  const lexemes='{"a":1.2300e+4,"b":18446744073709551615,"c":-0}';
  writeFileSync(input,file(row('k',lexemes)));
  command('convert-export',[input,numberPath]);
  assert.equal(readFileSync(numberPath,'utf8'),'{"index":{"_id":"k"}}\n'+lexemes+'\n');
  writeFileSync(input,data);
  const summary=JSON.parse(command('convert-export',[input,output]));
  const pairs=samples.map(([id,n])=>JSON.stringify({index:{_id:id}})+'\n'+source(n)+'\n').join('');
  assert.deepEqual(summary,{count:samples.length,sha256:hash(pairs)});
  assert.equal(statSync(output).mode&0o777,0o600);
  writeFileSync(input,file(records[0]));
  command('convert-export',[input,output],false);
  assert.equal(readFileSync(output,'utf8'),pairs);

  const auth=join(dir,'keys'),mapping=join(dir,'mapping.json');
  writeFileSync(auth,token+' admin\n',{mode:0o600});
  writeFileSync(mapping,JSON.stringify({mappings:{properties:{title:{type:'text'},value:{type:'long'}}}}));
  cli=spawn(binary,['--data',join(dir,'data'),'--bind','127.0.0.1:0','--auth-file',auth],{stdio:['ignore','pipe','ignore']});
  const lines=createInterface({input:cli.stdout});
  const [line]=await once(lines,'line',{signal:AbortSignal.timeout(10000)});
  lines.close();
  assert.match(line,/^RustSearch listening on http:\/\/127\.0\.0\.1:[0-9]+$/);
  const port=line.split(':').at(-1);
  command('import',[port,'inventory',output,mapping,join(dir,'checkpoint.sqlite')]);
  async function get(path) {
    const res=await fetch('http://127.0.0.1:'+port+'/inventory/'+path,{redirect:'error',
      headers:{authorization:'Bearer '+token},signal:AbortSignal.timeout(5000)});
    assert.equal(res.status,200);
    return JSON.parse(await res.text(),(_,v,ctx)=>typeof v==='number'?BigInt(ctx.source):v);
  }
  assert.equal((await get('_count')).count,BigInt(samples.length));
  for (const [id,n] of samples) {
    const doc=await get('_doc/'+encodeURIComponent(id));
    assert.equal(doc._id,id);
    assert.ok(doc._source.title==='PRIVATE café 🚲');
    assert.equal(doc._source.value,BigInt(n));
  }
  console.log('Verified conversion, refusal cases, real import and exact ID and integer readback');
} finally {
  if (cli?.pid && cli.exitCode===null && cli.signalCode===null) {
    cli.kill('SIGINT');
    await once(cli,'close',{signal:AbortSignal.timeout(10000)});
  }
  rmSync(dir,{recursive:true,force:true});
}
