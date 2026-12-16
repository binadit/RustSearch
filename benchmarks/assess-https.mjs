// Synthetic loopback TLS metadata. No configured source or operator credentials.
import assert from 'node:assert/strict';
import {execFile,execFileSync} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {chmodSync,mkdtempSync,readFileSync,readdirSync,rmSync,writeFileSync} from 'node:fs';
import {createServer} from 'node:https';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {promisify} from 'node:util';

const root=fileURLToPath(new URL('../',import.meta.url));
const dir=mkdtempSync(join(tmpdir(),'assess-https-'));
const config=join(dir,'private.json'),local=join(dir,'local.json');
const username='synthetic',password=randomBytes(32).toString('hex');
const auth='Basic '+Buffer.from(username+':'+password).toString('base64');
const index='private-index',secret='PRIVATE_METADATA_VALUE';
const mappings={_meta:{secret},properties:{[secret]:{type:'text',analyzer:secret},n:{type:'long'}}};
const settings={index:{analysis:{analyzer:{[secret]:{filter:[secret]}}},number_of_shards:1,api_key:secret,plugins:{[secret]:secret},default_pipeline:secret}};
const seen=[];
let mode,server;
function fixture(req,res) {
  seen.push([req.method,req.url]);
  if (req.headers.authorization!==auth) return res.writeHead(401).end(secret);
  const field=req.url==='/'+index+'/_mapping'?'mappings':'settings';
  if (mode==='late' && field==='settings') return res.writeHead(500).end(secret);
  if (mode===field || mode==='both') return res.writeHead(403).end(secret);
  if (mode==='redirect') return res.writeHead(302,{location:'/never'}).end();
  if (mode==='unknown') return res.writeHead(404).end(secret);
  if (mode==='invalid') return res.end('{'+secret);
  if (mode==='large') return res.end('x'.repeat(1048577));
  if (mode==='repeat') return res.end('{"private-index":{"mappings":{},"mappings":{}}}');
  if (mode==='empty') return res.end('{}');
  if (mode==='array') return res.end(JSON.stringify({[index]:{[field]:[]}}));
  const name=mode==='alias'?'other':index;
  const response={[name]:{[field]:field==='mappings'?mappings:settings}};
  if (mode==='multiple') response.second={};
  if (mode==='extra') response[name].error={reason:secret};
  res.end(JSON.stringify(response));
}

async function run(scenario,code,name=index) {
  mode=scenario;
  seen.length=0;
  let p;
  try {
    p=await promisify(execFile)(process.execPath,[join(root,'tools/assess-https.mjs'),
      String(server.address().port),name,config],{timeout:10000,env:{}});
    assert.equal(code,0);
  } catch (error) {
    assert.equal(error.code,code);
    p=error;
  }
  for (const hidden of [index,password,username,secret,config,auth]) assert.ok(!(p.stdout+p.stderr).includes(hidden));
  if (code===1) {
    assert.equal(p.stdout,'');
    assert.equal(p.stderr,'Source metadata assessment unavailable\n');
    return;
  }
  assert.deepEqual(seen,[['GET','/'+index+'/_mapping'],['GET','/'+index+'/_settings']]);
  assert.equal(p.stderr,'');
  const {coverage,...report}=JSON.parse(p.stdout);
  const sections={mappings,settings};
  delete sections[scenario];
  writeFileSync(local,JSON.stringify({indices:{[index]:sections}}));
  const expected=execFileSync(process.execPath,[join(root,'tools/assess.mjs'),local],{encoding:'utf8'});
  assert.equal(JSON.stringify(report)+'\n',expected);
  assert.deepEqual(coverage,{
    mappings:scenario==='mappings'?'unknown_forbidden':'inspected',
    settings:scenario==='settings'?'unknown_forbidden':'inspected'
  });
  assert.equal(report.indices[0].fields,scenario==='mappings'?null:2);
  assert.equal(report.indices[0].settings===null,scenario==='settings');
  for(const key of ['plugin_settings','ingest_pipeline']){
    assert.equal(report.indices[0].review[key],scenario==='settings'?undefined:1);
  }
  assert.equal(report.plugins,null);
  assert.equal(report.scripts,null);
}

try {
  const key=join(dir,'key'),pem=join(dir,'cert');
  execFileSync('openssl',['req','-x509','-newkey','rsa:2048','-nodes','-days','1',
    '-subj','/CN=fixture','-addext','subjectAltName=IP:127.0.0.1','-keyout',key,'-out',pem],{stdio:'ignore'});
  const ca=readFileSync(pem,'utf8');
  server=createServer({key:readFileSync(key),cert:ca},fixture);
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  writeFileSync(config,JSON.stringify({username,password,ca}),{mode:0o600});
  await run('ok',0);
  await run('settings',2);
  await run('mappings',2);
  await run('late',1);
  assert.equal(seen.length,2);
  await run('both',1);
  assert.equal(seen.length,2);
  for (const scenario of ['redirect','unknown','invalid','large','repeat','empty','array','alias','multiple','extra']) {
    await run(scenario,1);
    assert.equal(seen.length,1);
  }
  for (const name of ['a,b','*','%2F','a?b','_all','a/b']) {
    await run('ok',1,name);
    assert.equal(seen.length,0);
  }
  writeFileSync(config,JSON.stringify({username,password:'wrong',ca}));
  await run('ok',1);
  assert.equal(seen.length,1);
  chmodSync(config,0o644);
  await run('ok',1);
  assert.equal(seen.length,0);
  assert.deepEqual(readdirSync(dir).sort(),['cert','key','local.json','private.json']);
  console.log('Verified scoped TLS metadata, partial coverage, redaction and offline CLI parity');
} finally { server?.close(); rmSync(dir,{recursive:true,force:true}); }
