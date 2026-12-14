// Temporary TLS fixture with synthetic metadata and explicit read boundaries.
import assert from 'node:assert/strict';
import {execFile,execFileSync} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {mkdtempSync,readFileSync,rmSync,writeFileSync,existsSync,chmodSync,symlinkSync} from 'node:fs';
import {createServer} from 'node:https';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {promisify} from 'node:util';

const dir=mkdtempSync(join(tmpdir(),'source-tls-'));
const password=randomBytes(32).toString('hex');
const username='reader';
const auth='Basic '+Buffer.from(username+':'+password).toString('base64');
const config=join(dir,'private.json');
let accepted=0, denied=0, closed=0, redirected=0;
function cert(label,san) {
  const key=join(dir,label+'.key'), pem=join(dir,label+'.pem');
  execFileSync('openssl',['req','-x509','-newkey','rsa:2048','-nodes','-days','1',
    '-subj','/CN=fixture','-addext','subjectAltName='+san,'-keyout',key,'-out',pem],{stdio:'ignore'});
  return {key:readFileSync(key),cert:readFileSync(pem,'utf8')};
}
const shards={total:1,successful:1,failed:0};
function fixture(req,res) {
  res.setHeader('content-type','application/json');
  const reply=body=>res.end(JSON.stringify(body));
  if (req.headers.authorization!==auth) { denied++; res.writeHead(401).end(); return; }
  accepted++;
  if (req.url==='/redirect/_mapping') {
    redirected++;
    res.writeHead(307,{location:'/inventory/_mapping'}).end();
  } else if (req.url==='/inventory/_mapping' && req.method==='GET') {
    reply({inventory:{mappings:{properties:{tag:{type:'keyword'}}}}});
  } else if (req.url==='/inventory/_search/point_in_time?keep_alive=30s' && req.method==='POST') {
    reply({pit_id:'fixture',_shards:shards});
  } else if (req.url==='/_search' && req.method==='POST') {
    reply({pit_id:'fixture',timed_out:false,_shards:shards,hits:{total:{value:0,relation:'eq'},hits:[]}});
  } else if (req.url==='/_search/point_in_time' && req.method==='DELETE') {
    closed++;
    reply({pits:[{pit_id:'fixture',successful:true}]});
  } else { denied++; res.writeHead(403).end(); }
}
async function run(server,index,success,path=config) {
  const target=join(dir,randomBytes(8).toString('hex'));
  let p;
  try {
    p=await promisify(execFile)(process.execPath,['tools/export.mjs',String(server.address().port),
      index,target,'--https',path],{timeout:15000,env:{}});
    assert.ok(success);
  } catch (e) {
    assert.equal(e.code,1);
    assert.ok(!success);
    p=e;
  }
  assert.equal(existsSync(target),success);
  assert.ok(![p.stderr,p.stdout].some(s=>s.includes(auth)||s.includes(password)));
  if (success) {
    assert.equal(JSON.parse(p.stdout).count,0);
    assert.equal(p.stdout,readFileSync(target,'utf8'));
  } else {
    assert.equal(p.stdout,'');
    assert.equal(p.stderr,'Export failed. Check source, limits and output location.\n');
  }
}
try {
  const good=cert('good','IP:127.0.0.1'), wrong=cert('wrong','DNS:localhost');
  const set=(ca,pass=password)=>writeFileSync(config,JSON.stringify({username,password:pass,ca}),{mode:0o600});
  for (const identity of [good,wrong]) {
    const server=createServer(identity,fixture);
    await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
    try {
      set(identity.cert);
      const n=accepted;
      if (identity===wrong) {
        await run(server,'inventory',false);
        assert.equal(accepted,n);
        continue;
      }
      await run(server,'inventory',true);
      assert.equal(closed,1);
      await run(server,'denied',false);
      await run(server,'redirect',false);
      assert.equal(redirected,1);
      assert.equal(accepted,n+6);
      set(good.cert,'incorrect');
      await run(server,'inventory',false);
      assert.equal(denied,2);
      set(wrong.cert);
      await run(server,'inventory',false);
      set(good.cert);
      chmodSync(config,0o644);
      await run(server,'inventory',false);
      chmodSync(config,0o600);
      symlinkSync(config,config+'.link');
      await run(server,'inventory',false,config+'.link');
      assert.equal(accepted,n+6);
    } finally {server.close();}
  }
  assert.equal(denied,2);
  console.log('Verified TLS source identity, grants, redirects, file permissions and redaction');
} finally {rmSync(dir,{recursive:true,force:true});}
