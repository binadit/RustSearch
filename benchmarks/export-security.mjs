// Disposable OpenSearch 3.9.0 with the matching official Security plugin.
// Pass extracted, verified minimal and bundled distributions in that order.
import assert from 'node:assert/strict';
import {spawn,spawnSync} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {once} from 'node:events';
import {mkdirSync,cpSync,existsSync,mkdtempSync,readFileSync,rmSync,writeFileSync} from 'node:fs';
import {request} from 'node:https';
import {createInterface} from 'node:readline';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {setTimeout as delay} from 'node:timers/promises';
import {records} from '../tools/export-records.mjs';

const [minimal,bundle,binary]=process.argv.slice(2);
assert.ok([4,5].includes(process.argv.length) && process.env.OPENSEARCH_JAVA_HOME && !process.env.NODE_DEBUG);
assert.ok(existsSync(join(minimal,'lib','opensearch-3.9.0.jar')));
const plugin='opensearch-security';
const assessor=fileURLToPath(new URL('../tools/assess-https.mjs',import.meta.url));
const exporter=fileURLToPath(new URL('../tools/export.mjs',import.meta.url));
process.umask(0o077);
const work=mkdtempSync(join(tmpdir(),'rs-security-'));
const config=join(work,'config'), security=join(config,plugin);
const admin='fixture_admin', reader='fixture_reader';
const passwords=new Map([admin,reader].map(user=>[user,randomBytes(24).toString('hex')]));
const java=resolve(process.env.OPENSEARCH_JAVA_HOME);
let instance,port,ca;

async function freePort() {
  const socket=createServer();
  socket.listen(0,'127.0.0.1');
  await once(socket,'listening');
  const port=socket.address().port;
  await new Promise(resolve=>socket.close(resolve));
  return port;
}

function local(binary,args,input,env={}) {
  const result=spawnSync(binary,args,{cwd:config,encoding:'utf8',input,timeout:30000,env:{PATH:process.env.PATH,HOME:work,...env}});
  if (result.status!==0) throw new Error('Local fixture setup failed');
  return result.stdout;
}

function credentials() {
  const store=randomBytes(32).toString('hex');
  local(join(java,'bin','keytool'),['-genkeypair','-keyalg','RSA','-keysize','2048','-dname','CN=localhost',
    '-ext','SAN=ip:127.0.0.1,dns:localhost','-ext','BC=ca:true','-validity','1','-alias','node',
    '-keystore','fixture.p12','-storetype','PKCS12','-storepass:env','FIXTURE_PASS'],undefined,{FIXTURE_PASS:store});
  // Use only the bundled JDK and plugin jars. No secret on the command line.
  const source=join(work,'Fixture.java');
  writeFileSync(source,`import java.io.*;
import java.util.Base64;
import java.security.KeyStore;
import java.nio.file.*;
import com.password4j.Password;
class Fixture {
  static void pem(String file, String kind, byte[] data) throws Exception {
    Files.writeString(Path.of(file),"-----BEGIN "+kind+"-----\\n"+Base64.getMimeEncoder().encodeToString(data)+"\\n-----END "+kind+"-----\\n");
  }
  public static void main(String[] args) throws Exception {
    var input = new BufferedReader(new InputStreamReader(System.in));
    var password=input.readLine().toCharArray();
    var store=KeyStore.getInstance(new File("fixture.p12"),password);
    pem("node.key","PRIVATE KEY",store.getKey("node",password).getEncoded());
    pem("node.pem","CERTIFICATE",store.getCertificate("node").getEncoded());
    for(int i=0;i<2;i++) System.out.println(Password.hash(input.readLine()).withBcrypt().getResult());
  }
}`);
  const result=local(join(java,'bin','java'),['-cp',join(work,'plugins',plugin,'*')+':'+join(work,'lib','*'),source],
    [store,...passwords.values(),''].join('\n'));
  rmSync(join(config,'fixture.p12'));
  rmSync(source);
  const hashes=result.trim().split('\n').filter(v=>/^\$2[aby]\$\d\d\$[A-Za-z0-9./]{53}$/.test(v));
  assert.equal(hashes.length,2);
  return [admin,reader].map((name,i)=>name+':\n  hash: "'+hashes[i]+'"\n  reserved: true\n').join('');
}

async function setup() {
  for (const path of ['bin','lib','agent','modules','config/jvm.options','config/jvm.options.d','config/log4j2.properties']) {
    cpSync(join(minimal,path),join(work,path),{recursive:true,dereference:true});
  }
  cpSync(join(bundle,'plugins',plugin),join(work,'plugins',plugin),{recursive:true,dereference:true});
  cpSync(join(bundle,'config',plugin),security,{recursive:true,dereference:true});
  mkdirSync(join(work,'logs'));
  const users=credentials();
  ca=readFileSync(join(config,'node.pem'),'utf8');
  port=await freePort();
  let transport=await freePort();
  while (port===transport) transport=await freePort();
  writeFileSync(join(config,'opensearch.yml'),`cluster.name: private-test
node.name: fixture
discovery.type: single-node
network.host: 127.0.0.1
http.port: ${port}
transport.port: ${transport}
plugins.security.nodes_dn: ["CN=localhost"]
plugins.security.ssl.transport.pemcert_filepath: node.pem
plugins.security.ssl.transport.pemkey_filepath: node.key
plugins.security.ssl.transport.pemtrustedcas_filepath: node.pem
plugins.security.ssl.http.enabled: true
plugins.security.ssl.http.pemcert_filepath: node.pem
plugins.security.ssl.http.pemkey_filepath: node.key
plugins.security.ssl.http.pemtrustedcas_filepath: node.pem
plugins.security.allow_default_init_securityindex: true
`);
  writeFileSync(join(security,'internal_users.yml'),`_meta:
  type: internalusers
  config_version: 2
`+users);
  writeFileSync(join(security,'roles_mapping.yml'),`_meta:
  type: rolesmapping
  config_version: 2
all_access:
  users: ["fixture_admin"]
export_visible:
  users: ["fixture_reader"]
`);
  writeFileSync(join(security,'roles.yml'),`_meta:
  type: roles
  config_version: 2
export_visible:
  cluster_permissions: ["cluster_composite_ops_ro"]
  index_permissions:
    - index_patterns: ["visible"]
      allowed_actions: ["read", "indices:admin/mappings/get", "indices:monitor/settings/get", "indices:data/read/point_in_time/*"]
`);
  writeFileSync(join(security,'config.yml'),`_meta:
  type: config
  config_version: 2
config:
  dynamic:
    http:
      anonymous_auth_enabled: false
    authc:
      basic_internal_auth_domain:
        http_enabled: true
        transport_enabled: true
        order: 0
        http_authenticator:
          type: basic
          challenge: true
        authentication_backend:
          type: intern
`);
}

function call(user,method,path,body) {
  return new Promise((resolve,reject)=>{
    const req=request({hostname:'127.0.0.1',port,method,path,ca,agent:false,signal:AbortSignal.timeout(10000),
      headers:{'content-type':'application/json',authorization:'Basic '+
        Buffer.from(user+':'+passwords.get(user)).toString('base64')}},res=>{
      res.resume();
      res.on('end',()=>resolve(res.statusCode)).on('error',reject);
    });
    req.on('error',reject).end(JSON.stringify(body));
  });
}
// The optional third argument runs a trusted CLI in the same private
// namespace. Only the fixture's setup uses an admin key and issues writes.
async function compareReads(binary,sourceConfig) {
  const script=fileURLToPath(new URL('../tools/compare-reads.mjs',import.meta.url));
  const folder=mkdtempSync(join(tmpdir(),'rs-comparison-'));
  const keys=join(folder,'keys'),scope=join(folder,'scope');
  const [owner,matching,reversed]=Array.from({length:3},()=>randomBytes(32).toString('hex'));
  let cli;
  try {
    writeFileSync(keys,owner+' admin\n'+matching+' read:visible\n'+reversed+' read:denied\n',{mode:0o600});
    cli=spawn(binary,['--data',join(folder,'data'),'--bind','127.0.0.1:0','--auth-file',keys],{
      env:{HOME:folder},stdio:['ignore','pipe','ignore']});
    const lines=createInterface({input:cli.stdout});
    const [line]=await once(lines,'line',{signal:AbortSignal.timeout(10000)});
    lines.close();
    assert.match(line,/^RustSearch listening on http:\/\/127\.0\.0\.1:[0-9]+$/);
    const target=line.split(':').at(-1);
    for(const index of ['visible','denied']) {
      const res=await fetch('http://127.0.0.1:'+target+'/'+index+'/_doc/a',{
        method:'PUT',redirect:'error',signal:AbortSignal.timeout(10000),
        headers:{authorization:'Bearer '+owner,'content-type':'application/json'},
        body:JSON.stringify({tag:index})});
      assert.equal(res.status,201);
      assert.equal((await res.json())._id,'a');
    }
    for (const [index,token,decision] of [
      ['visible',matching,'allowed'],['denied',matching,'denied'],
      ['denied',reversed,'gained'],['visible',reversed,'lost']
    ]) {
      writeFileSync(scope,JSON.stringify({index,ids:['a']}),{mode:0o600});
      const result=spawnSync(process.execPath,[script,String(port),target,sourceConfig,scope],{
        encoding:'utf8',env:{RUSTSEARCH_TOKEN:token},timeout:30000});
      assert.equal(result.status,token===matching?0:2);
      const counts={allowed:0,denied:0,gained:0,lost:0};
      counts[decision]=1;
      // Exact output allows no raw document, identity or credential.
      assert.ok(result.stderr==='' && result.stdout===JSON.stringify({mapping:counts,documents:counts})+'\n');
      console.log('Native read comparison: '+decision+' verified for mapping and document');
    }
  } finally {
    if (cli?.pid && cli.exitCode===null && cli.signalCode===null) {
      cli.kill('SIGINT');
      await once(cli,'close',{signal:AbortSignal.timeout(10000)});
    }
    rmSync(folder,{recursive:true,force:true});
  }
}

async function run() {
  await setup();
  instance=spawn(join(work,'bin','opensearch'),[],{cwd:work,stdio:'ignore',env:{
    PATH:process.env.PATH,HOME:work,OPENSEARCH_JAVA_HOME:java,
    OPENSEARCH_JAVA_OPTS:'-Xms512m -Xmx512m -XX:ActiveProcessorCount=2'}});
  for (let i=0;;i++) {
    assert.ok(i<240 && instance.exitCode===null && instance.signalCode===null,'OpenSearch fixture did not start');
    if (await call(admin,'GET','/').catch(()=>0)===200) break;
    await delay(500);
  }
  for (const index of ['visible','denied']) {
    assert.equal(await call(admin,'PUT','/'+index,{settings:{number_of_replicas:0},
      mappings:{properties:{tag:{type:'keyword'}}}}),200);
    assert.equal(await call(admin,'PUT','/'+index+'/_doc/a?refresh=true',{tag:index}),201);
  }
  assert.equal(await call(reader,'GET','/visible/_mapping'),200);
  assert.equal(await call(reader,'GET','/visible/_settings'),200);
  assert.equal(await call(reader,'GET','/denied/_mapping'),403);
  assert.equal(await call(reader,'GET','/denied/_settings'),403);
  assert.equal(await call(reader,'GET','/denied/_doc/a'),403);
  assert.equal(await call(reader,'PUT','/visible/_doc/a',{tag:'changed'}),403);
  const auth=join(work,'reader.json');
  writeFileSync(auth,JSON.stringify({username:reader,password:passwords.get(reader),ca}),{mode:0o600});
  for (const index of ['visible','denied']) {
    const assessment=spawnSync(process.execPath,[assessor,String(port),index,auth],
      {encoding:'utf8',env:{},timeout:30000});
    assert.equal(assessment.status,index==='visible'?0:1);
    // Check redaction before any diagnostic could print captured output.
    for (const hidden of [reader,passwords.get(reader),auth,ca,index,'tag']) {
      assert.ok(!(assessment.stdout+assessment.stderr).includes(hidden));
    }
    if (index==='visible') {
      assert.equal(assessment.stderr,'');
      const report=JSON.parse(assessment.stdout);
      assert.equal(report.format,'rustsearch-assessment-v1');
      assert.deepEqual(report.coverage,{mappings:'inspected',settings:'inspected'});
      assert.equal(report.indices.length,1);
      const [row]=report.indices;
      assert.equal(row.fields,1);
      assert.deepEqual(row.types,{keyword:1});
      assert.ok(row.settings.topology>=1 && row.settings.generated>=1);
      assert.equal(report.plugins,null);
      assert.equal(report.scripts,null);
    } else {
      assert.equal(assessment.stdout,'');
      assert.equal(assessment.stderr,'Source metadata assessment unavailable\n');
    }
    const file=join(work,index+'.ndjson');
    const result=spawnSync(process.execPath,[exporter,String(port),index,file,'--https',auth],
      {encoding:'utf8',env:{},timeout:30000});
    assert.equal(result.status,index==='visible'?0:1);
    assert.ok(!result.stdout.includes(passwords.get(reader)) && !result.stderr.includes(passwords.get(reader)));
    if (index==='visible') {
      const rows=Array.from(records(file));
      assert.equal(rows.length,1);
      assert.equal(rows[0].id,'a');
      assert.deepEqual(JSON.parse(rows[0].source),{tag:'visible'});
    } else assert.ok(!existsSync(file));
  }
  if (binary!==undefined) await compareReads(resolve(binary),auth);
  console.log('Scoped mapping and settings assessment, redaction and denied metadata verified');
  console.log('Authenticated OpenSearch export, denied index and write refusal verified');
}
try { await run(); }
finally {
  if (instance?.pid && instance.exitCode===null && instance.signalCode===null) {
    instance.kill('SIGTERM');
    await once(instance,'close',{signal:AbortSignal.timeout(30000)});
  }
  rmSync(work,{recursive:true,force:true});
}
