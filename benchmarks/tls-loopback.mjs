// Disposable CA, TLS listener and authenticated HTTP backend on IPv4 loopback.
import assert from 'node:assert/strict';
import {execFileSync,spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {once} from 'node:events';
import {mkdtempSync,readFileSync,rmSync,writeFileSync} from 'node:fs';
import http from 'node:http';
import https from 'node:https';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {listen} from '../tools/tls-loopback.mjs';

assert.equal(process.argv.length,3,'Usage: node benchmarks/tls-loopback.mjs BINARY');
assert.ok(!process.env.NODE_DEBUG && !process.env.NODE_DEBUG_NATIVE,'Disable Node debug output');
process.umask(0o077);
const work=mkdtempSync(join(tmpdir(),'rustsearch-tls-'));
const host='127.0.0.1';
function certificates(){
  const issue=(...args)=>execFileSync('openssl',args,{cwd:work,stdio:'ignore',timeout:15000});
  const fresh=['-newkey','rsa:2048','-nodes','-sha256'];
  for(const name of ['trusted','unrelated']){
    issue('req','-x509',...fresh,'-subj','/CN='+name,'-days','1',
      '-addext','basicConstraints=critical,CA:TRUE','-addext','keyUsage=critical,keyCertSign,cRLSign',
      '-keyout',name+'.key','-out',name+'.pem');
  }
  issue('req','-new',...fresh,'-subj','/CN=private-test','-keyout','server.key','-out','server.csr');
  writeFileSync(join(work,'extensions'),'basicConstraints=critical,CA:FALSE\nsubjectAltName=IP:127.0.0.1\nextendedKeyUsage=serverAuth\n');
  issue('x509','-req','-in','server.csr','-CA','trusted.pem','-CAkey','trusted.key','-CAcreateserial',
    '-sha256','-days','1','-extfile','extensions','-out','server.pem');
  const read=name=>readFileSync(join(work,name));
  return {key:read('server.key'),cert:read('server.pem'),ca:read('trusted.pem'),other:read('unrelated.pem')};
}

function send({port,ca},method,path,token,body){
  const payload=body===undefined ? undefined : JSON.stringify(body);
  const headers={};
  if(token)headers.authorization='Bearer '+token;
  if(payload){
    headers['content-type']='application/json';
    headers['content-length']=Buffer.byteLength(payload);
  }
  return new Promise((resolve,reject)=>{
    const req=(ca?https:http).request({host,port,ca,rejectUnauthorized:true,agent:false,
      method,path,headers,signal:AbortSignal.timeout(5000)},res=>{
      const chunks=[];
      res.on('error',reject);
      res.on('data',chunk=>chunks.push(chunk));
      res.on('end',()=>resolve({status:res.statusCode,text:Buffer.concat(chunks).toString('utf8')}));
    });
    req.on('error',reject);
    req.end(payload);
  });
}

async function probe(){
  const {key,cert,ca,other}=certificates();
  const [admin,reader,denied]=Array.from({length:3},()=>randomBytes(32).toString('hex'));
  const grants=join(work,'grants');
  writeFileSync(grants,admin+' admin\n'+reader+' read:tickets\n'+denied+' read:other\n',{mode:0o600});
  const child=spawn(resolve(process.argv[2]),['--bind',host+':0','--auth-file',grants,'--data',join(work,'db')],
    {stdio:['ignore','pipe','ignore'],timeout:45000,killSignal:'SIGKILL'});
  const stopped=once(child,'close');
  let server;
  try{
    const lines=createInterface({input:child.stdout});
    const [line]=await once(lines,'line',{signal:AbortSignal.timeout(10000)});
    lines.close();
    const port=Number(/^RustSearch listening on http:\/\/127\.0\.0\.1:(\d+)$/.exec(line)?.[1]);
    assert.ok(port>0 && port<=65535,'local backend did not start');
    const plain={port};
    for(const state of ['open','closed']){
      assert.equal((await send(plain,'PUT','/tickets/_doc/'+state,admin,{state})).status,201);
    }
    server=await listen({key,cert,port});
    assert.equal(server.address().address,host);
    const tls={port:server.address().port,ca};
    await assert.rejects(send({...tls,ca:other},'GET','/healthz'),err=>
      ['UNABLE_TO_VERIFY_LEAF_SIGNATURE','UNABLE_TO_GET_ISSUER_CERT_LOCALLY','SELF_SIGNED_CERT_IN_CHAIN'].includes(err.code));
    const query={query:{term:{'state.keyword':'open'}}};
    for(const token of [admin,reader,denied,null]){
      for(const path of ['/healthz','/tickets/_count','/tickets/_search']){
        const health=path==='/healthz';
        const expected=!token?401:token===admin || (token===reader && !health)?200:403;
        const request=target=>send(target,health?'GET':'POST',path,token,health?undefined:query);
        const direct=await request(plain),secured=await request(tls);
        assert.equal(direct.status,expected,path+' backend');
        assert.equal(secured.status,expected,path+' TLS');
        if(expected!==200){
          assert.ok(direct.text===secured.text,'different refusal bodies');
          continue;
        }
        for(const reply of [direct,secured]){
          let data;
          try{data=JSON.parse(reply.text)}catch{assert.fail("Invalid JSON reply")}
          if(health)assert.equal(data.ok,true);
          else if(path.endsWith('_count'))assert.equal(data.count,1);
          else{
            assert.equal(data.hits.total.value,1);
            assert.equal(data.hits.hits.length,1);
            assert.ok(data.hits.hits[0]._id==='open' && data.hits.hits[0]._source.state==='open');
          }
        }
      }
    }
    for(const [method,path] of [['POST','/other/_count'],['POST','/tickets/_search?size=1'],
        ['GET','/tickets/_mapping'],['PUT','/tickets/_doc/new']]){
      assert.equal((await send(tls,method,path,admin,method==='GET'?undefined:query)).status,403);
    }
    assert.equal((await send(tls,'POST','/tickets/_count',admin,{padding:'x'.repeat(65536)})).status,400);
    assert.equal((await send(plain,'GET','/tickets/_doc/new',admin)).status,404);
    console.log('Private TLS passed 12 HTTP comparisons, route and size limits and rejected an unrelated CA.');
  }finally{
    child.kill('SIGTERM');
    if(server){
      const closed=new Promise(done=>server.close(done));
      server.closeAllConnections();
      await closed;
    }
    await stopped;
  }
}
try{await probe()}
finally{rmSync(work,{force:true,recursive:true})}
