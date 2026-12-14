// Synthetic HTTPS source and disposable authenticated RustSearch CLI.
import assert from 'node:assert/strict';
import {spawn,execFile,execFileSync} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {once} from 'node:events';
import {chmodSync,mkdtempSync,readFileSync,rmSync,symlinkSync,writeFileSync} from 'node:fs';
import {createServer} from 'node:https';
import {createServer as plainServer} from 'node:http';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {fileURLToPath} from 'node:url';
import {promisify} from 'node:util';

const root=fileURLToPath(new URL('../',import.meta.url));
const binary=resolve(process.env.CARGO_TARGET_DIR||join(root,'target'),'debug/rustsearch');
const dir=mkdtempSync(join(tmpdir(),'compare-reads-'));
const config=join(dir,'config'),scope=join(dir,'scope'),auth=join(dir,'keys');
const index='private-stock',alias='private-alias',ids=['private-a','private-b'];
const secret=()=>randomBytes(32).toString('hex');
const [admin,reader,denied,password]=Array.from({length:4},secret);
const username='private-reader', basic='Basic '+Buffer.from(username+':'+password).toString('base64');
const seen=[];
let source,cli,sourcePort,targetPort,scenario;
function fixture(req,res) {
  seen.push([req.method,req.url,req.headers.authorization===basic]);
  const [,name,op,id]=req.url.split('/');
  const mapping=op==='_mapping';
  const reply=(status,data)=>{ res.writeHead(status,{'content-type':'application/json'}); res.end(JSON.stringify(data)); };
  if(scenario==='deny'||(scenario==='partial'&&id===ids[1])) {
    return reply(403,{error:{type:'security_exception',reason:password},status:403});
  }
  if(id===ids[1]) {
    if(scenario==='redirect') return res.writeHead(302,{location:'/private-redirect'}).end();
    if(scenario==='missing') return reply(404,{found:false});
    if(scenario==='unauthorized') return reply(401,{});
    if(scenario==='overload') return reply(429,{});
    if(scenario==='large') return reply(200,{content:'x'.repeat(1048576)});
    if(scenario==='malformed') return res.end('{"bad":');
    if(scenario==='duplicate') return res.end('{"found":true,"found":true}');
    if(scenario==='incomplete') return reply(200,{_index:name,_id:id,found:true});
  }
  if(mapping) return reply(200,{[scenario==='wrong-map'?'other':name]:{mappings:{properties:{tag:{type:'keyword'}}}}});
  return reply(200,{_index:scenario==='wrong-index'?'other':name,
    _id:scenario==='wrong-id'?'other':id,found:true,_source:{tag:password}});
}
function expected(same,gained=0,lost=0){ return {allowed:same,denied:0,gained,lost}; }
async function test(mode,token,exit,input={index,ids},file=scope) {
  if(file===scope) writeFileSync(scope,typeof input==='string'?input:JSON.stringify(input),{mode:0o600});
  seen.length=0;
  scenario=mode;
  let outcome;
  try {
    outcome=await promisify(execFile)(process.execPath,[join(root,'tools/compare-reads.mjs'),
      sourcePort,targetPort,config,file],{timeout:15000,env:{RUSTSEARCH_TOKEN:token}});
    assert.equal(exit,0);
  } catch(error) {
    assert.equal(error.code,exit);
    outcome=error;
  }
  for(const hidden of ['private-',config,file,username,password,basic,token]) {
    assert.ok(!(outcome.stdout+outcome.stderr).includes(hidden));
  }
  assert.ok(seen.every(([method,path,valid])=>method==='GET' && valid &&
    !path.includes('redirect') && !path.includes('?')));
  if(exit===1) {
    assert.equal(outcome.stdout,'');
    assert.equal(outcome.stderr,'Read comparison incomplete\n');
    return;
  }
  assert.equal(outcome.stderr,'');
  assert.deepEqual(seen.map(([,path])=>path),['/'+index+'/_mapping',...ids.map(id=>'/'+index+'/_doc/'+id)]);
  const report=JSON.parse(outcome.stdout);
  assert.deepEqual(Object.keys(report).sort(),['documents','mapping']);
  return report;
}
try {
  const key=join(dir,'key'),cert=join(dir,'cert');
  execFileSync('openssl',['req','-x509','-newkey','rsa:2048','-nodes','-days','1',
    '-subj','/CN=fixture','-addext','subjectAltName=IP:127.0.0.1','-keyout',key,'-out',cert],{stdio:'ignore'});
  const ca=readFileSync(cert,'utf8');
  source=createServer({key:readFileSync(key),cert:ca},fixture);
  source.listen(0,'127.0.0.1');
  await once(source,'listening');
  sourcePort=String(source.address().port);
  writeFileSync(config,JSON.stringify({username,password,ca}),{mode:0o600});
  writeFileSync(auth,admin+' admin\n'+reader+' read:'+index+' read:'+alias+'\n'+denied+' read:another\n',{mode:0o600});
  cli=spawn(binary,['--data',join(dir,'data'),'--bind','127.0.0.1:0','--auth-file',auth],{stdio:['ignore','pipe','ignore']});
  const lines=createInterface({input:cli.stdout});
  const [line]=await once(lines,'line',{signal:AbortSignal.timeout(10000)});
  lines.close();
  assert.match(line,/^RustSearch listening on http:\/\/127\.0\.0\.1:[0-9]+$/);
  targetPort=line.split(':').at(-1);
  async function seed(path,status) {
    const reply=await fetch('http://127.0.0.1:'+targetPort+'/'+index+path,{method:'PUT',redirect:'error',
      headers:{authorization:'Bearer '+admin,'content-type':'application/json'},
      signal:AbortSignal.timeout(5000),body:path.startsWith('/_doc/')?'{"tag":"public"}':'{}'});
    assert.equal(reply.status,status);
    await reply.arrayBuffer();
  }
  for(const id of ids) await seed('/_doc/'+id,201);
  await seed('/_alias/'+alias,200);
  assert.deepEqual(await test('allow',reader,0),{mapping:expected(1),documents:expected(2)});
  assert.deepEqual(await test('partial',reader,2),{mapping:expected(1),documents:expected(1,1)});
  assert.deepEqual(await test('allow',denied,2),{mapping:expected(0,0,1),documents:expected(0,0,2)});
  assert.deepEqual(await test('deny',reader,2),{mapping:expected(0,1),documents:expected(0,2)});
  assert.deepEqual(await test('deny',denied,0),{
    mapping:{...expected(0),denied:1},documents:{...expected(0),denied:2}});
  for(const mode of ['wrong-map','wrong-index','wrong-id','redirect','missing','unauthorized','overload','large','duplicate','malformed','incomplete']) {
    await test(mode,reader,1);
  }
  await test('allow',reader,1,{index,ids:['absent']});
  await test('allow',reader,1,{index:alias,ids});
  await test('allow',secret(),1);
  // No bearer token may leave the comparator until a target has requested one.
  const real=targetPort, challenged=[];
  const open=plainServer((req,res)=>{
    challenged.push([req.method,req.url,req.headers.authorization!==undefined]);
    res.end('{}');
  });
  open.listen(0,'127.0.0.1');
  await once(open,'listening');
  try {
    targetPort=String(open.address().port);
    await test('allow',reader,1);
    assert.deepEqual(challenged,[['GET','/'+index+'/_mapping',false]]);
    assert.equal(seen.length,0);
  } finally { targetPort=real; open.close(); }

  for(const input of [{index:'*',ids},{index:'healthz',ids},{index,ids:[]},{index,ids:[...ids,...ids]},
    {index,ids:['..']},{index,ids:['x/y']},{index,ids:['%2F']},{index,ids:['id?arg']},
    {index,ids:Array.from({length:65},(_,i)=>String(i))},{index,ids,extra:true},
    '{"index":"a","index":"b","ids":["x"]}']) {
    await test('allow',reader,1,input);
    assert.equal(seen.length,0);
  }
  symlinkSync(scope,join(dir,'link'));
  await test('allow',reader,1,undefined,join(dir,'link'));
  chmodSync(scope,0o644);
  await test('allow',reader,1);
  assert.equal(seen.length,0);
  console.log('Verified scoped HTTPS and authenticated CLI GET comparisons, grants, refusals and incomplete evidence');
} finally {
  source?.close();
  if(cli?.pid && cli.exitCode===null && cli.signalCode===null) {
    cli.kill('SIGINT');
    await once(cli,'close',{signal:AbortSignal.timeout(10000)});
  }
  rmSync(dir,{recursive:true,force:true});
}
