// The comparator is offline. Only this fixture provisions and probes a test CLI.
import assert from 'node:assert/strict';
import {spawn,spawnSync} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {once} from 'node:events';
import {mkdtempSync,readFileSync,rmSync,symlinkSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {fileURLToPath} from 'node:url';

const root=fileURLToPath(new URL('../',import.meta.url));
const binary=resolve(process.env.CARGO_TARGET_DIR||join(root,'target'),'debug/rustsearch');
const dir=mkdtempSync(join(tmpdir(),'compare-access-'));
const input=join(dir,'private.json'),auth=join(dir,'keys');
const tokens=Array.from({length:3},()=>randomBytes(32).toString('hex'));
const identities=['private-one','private-two'], indices=['private-east','private-west'];
const source=identities.flatMap((identity,i)=>indices.map((index,j)=>({
  identity,index,read:i===j,write:i===1 && j===0
})));
const sample={format:'rustsearch-access-v1',identities,indices,source,target:source.toReversed()};
const description={identities:2,indices:2,pairs:4};
const equal={...description,read:{gained:0,lost:0},write:{gained:0,lost:0}};
const different={...description,read:{gained:1,lost:1},write:{gained:1,lost:1}};
function run(code,path=input) {
  const {status,stdout,stderr}=spawnSync(process.execPath,[join(root,'tools/compare-access.mjs'),path],
    {encoding:'utf8',timeout:5000});
  assert.ok(!(stdout+stderr).includes('private'));
  for (const token of tokens) assert.ok(!(stdout+stderr).includes(token));
  assert.equal(status,code);
  if (code===1) {
    assert.equal(stdout,'');
    assert.equal(stderr,'Access comparison incomplete\n');
  } else {
    assert.equal(stderr,'');
    return JSON.parse(stdout);
  }
}
function test(data,code=1) {
  const raw=typeof data==='string'?data:JSON.stringify(data);
  writeFileSync(input,raw,{mode:0o600});
  const result=run(code);
  assert.equal(readFileSync(input,'utf8'),raw);
  return result;
}
let cli;
try {
  assert.deepEqual(test(sample,0),equal);
  assert.deepEqual(test({...sample,target:source.map((r,i)=>i===0?{...r,read:false,write:true}:
    i===2?{...r,read:true,write:false}:r)},2),different);
  for (const side of ['source','target']) {
    for (const first of [{read:true},{write:false},{read:null,write:true},{read:'false',write:false},
      {read:false,write:true,admin:true},{read:true,write:false,identity:'other'},
      {read:false,write:false,index:'*'}]) {
      test({...sample,[side]:[{identity:identities[0],index:indices[0],...first},...source.slice(1)]});
    }
    test({...sample,[side]:[source[1],...source.slice(1)]});
    test({...sample,[side]:source.slice(1)});
    test({...sample,[side]:undefined});
  }
  for (const bad of [{identities:[]},{indices:[]},{identities:[...identities,identities[0]]},
    {indices:[...indices,'missing']},{identities:[...identities,'absent']},
    {source:source.slice(1),target:source.slice(1)},{format:'x'},{keys:tokens},{roles:[]}]) test({...sample,...bad});
  test(JSON.stringify(sample).replace('"read":true','"r\\u0065ad":false,"read":true'));
  test(' '.repeat(1024*1024+1));
  const names=Array.from({length:64},(_,i)=>'n'+i);
  const rows=names.flatMap(identity=>names.map(index=>({identity,index,read:false,write:false})));
  const maximum={...sample,identities:names,indices:names,source:rows,target:rows};
  assert.equal(test(maximum,0).pairs,4096);
  const extra=names.map(index=>({identity:'extra',index,read:false,write:false}));
  test({...maximum,identities:[...names,'extra'],source:rows.concat(extra),target:rows.concat(extra)});
  test(sample,0);
  symlinkSync(input,join(dir,'link'));
  run(1,join(dir,'link'));
  run(1,dir);

  // The target token grants differ from the synthetic source's intended rights.
  writeFileSync(auth,tokens[0]+' admin\n'+tokens[1]+' write:private-east\n'+
    tokens[2]+' read:private-east read:private-west\n',{mode:0o600});
  cli=spawn(binary,['--data',join(dir,'data'),'--bind','127.0.0.1:0','--auth-file',auth],{stdio:['ignore','pipe','ignore']});
  const lines=createInterface({input:cli.stdout});
  const [line]=await once(lines,'line',{signal:AbortSignal.timeout(10000)});
  lines.close();
  assert.match(line,/^RustSearch listening on http:\/\/127\.0\.0\.1:[0-9]+$/);
  async function allowed(index,token,method) {
    const headers={authorization:'Bearer '+token,'content-type':'application/json'};
    const response=await fetch('http://127.0.0.1:'+line.split(':').at(-1)+'/'+index+'/_doc/a',{
      method,redirect:'error',headers,body:method==='PUT'?'{"qty":7}':undefined,signal:AbortSignal.timeout(5000)});
    await response.arrayBuffer();
    if (response.status===403) return false;
    assert.equal(response.status,token===tokens[0]?201:200);
    return true;
  }
  for (const index of indices) assert.ok(await allowed(index,tokens[0],'PUT'));
  const target=[];
  for (const {identity,index} of source) {
    const token=tokens[identities.indexOf(identity)+1];
    target.push({identity,index,read:await allowed(index,token,'GET'),write:await allowed(index,token,'PUT')});
  }
  assert.deepEqual(test({...sample,target},2),different);
  assert.deepEqual(test({...sample,source:target,target},0),equal);
  console.log('Verified access gains, losses and incomplete scope against an isolated authenticated CLI');
} finally {
  if (cli?.pid && cli.exitCode===null && cli.signalCode===null) {
    cli.kill('SIGINT');
    await once(cli,'close',{signal:AbortSignal.timeout(10000)});
  }
  rmSync(dir,{recursive:true,force:true});
}
