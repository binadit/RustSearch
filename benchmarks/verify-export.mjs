// Disposable CLI with independent credentials. Never contact an operator's server.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {createHash,randomBytes} from 'node:crypto';
import {once} from 'node:events';
import {mkdtempSync,rmSync,writeFileSync} from 'node:fs';
import {createServer} from 'node:http';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {fileURLToPath} from 'node:url';

const root=fileURLToPath(new URL('../',import.meta.url));
const binary=resolve(process.env.CARGO_TARGET_DIR||join(root,'target'),'debug/rustsearch');
const dir=mkdtempSync(join(tmpdir(),'verify-export-'));
const input=join(dir,'inventory'), auth=join(dir,'keys');
const tokens=Array.from({length:5},()=>randomBytes(32).toString('hex'));
const [admin,reader,writer,other,alias]=tokens;
const hash=data=>createHash('sha256').update(data).digest('hex');
const source=(value,array='[1,2]')=>'{"value":'+value+',"title":"PRIVATE café","record":{"z":1.2300e+4,"a":'+array+'}}';
const row=(id,data)=>'{"_id":"'+id+'","_source":'+data+',"sha256":"'+hash(data)+'"}\n';
const file=rows=>rows.join('')+JSON.stringify({format:'rustsearch-export-v1',count:rows.length,sha256:hash(rows.join(''))})+'\n';
const entries=Array.from({length:70},(_,i)=>['id'+String(i).padStart(3,'0'),source(String(9223372036854775807n-BigInt(i)))]);
const data=file(entries.map(([id,src])=>row(id,src)));
let port,cli;
async function verify(code,token=reader,index='inventory',endpoint=port) {
  const child=spawn(process.execPath,[join(root,'tools/verify-export.mjs'),endpoint,index,input],
    {env:{RUSTSEARCH_TOKEN:token},timeout:15000});
  let out='',err='';
  child.stdout.on('data',v=>out+=v);
  child.stderr.on('data',v=>err+=v);
  const [status]=await once(child,'close');
  for (const secret of [...tokens,'PRIVATE','id000']) assert.ok(!(out+err).includes(secret));
  assert.equal(status,code);
  if (code===1) {
    assert.equal(out,'');
    assert.equal(err,'Export verification incomplete\n');
  } else {
    assert.equal(err,'');
    return JSON.parse(out);
  }
}
async function call(method,path,body,token=admin,expected=200) {
  const res=await fetch('http://127.0.0.1:'+port+path,{method,body,redirect:'error',
    headers:{authorization:'Bearer '+token,'content-type':path.endsWith('_bulk')?'application/x-ndjson':'application/json'},
    signal:AbortSignal.timeout(5000)});
  assert.equal(res.status,expected);
  if (res.ok) return res.json();
}
let mode,reads=0;
const stub=createServer(async (req,res)=>{
  assert.ok(req.headers.authorization==='Bearer '+reader);
  for await (const _ of req) { /* drain */ }
  if (req.url==='/inventory/_stats/docs') {
    reads++;
    if (mode==='swap') writeFileSync(input,file([row('a','{"value":2}')]));
    const count=mode==='drift'?reads:1;
    const counts={primaries:{docs:{count}},total:{docs:{count}}};
    res.end(JSON.stringify({_shards:{total:1,successful:1,failed:0},indices:{inventory:counts},_all:counts}));
    return;
  }
  assert.equal(req.url,'/inventory/_mget');
  const doc={_id:'a',_index:'inventory',found:true,_source:{value:1}};
  if (mode==='duplicate') return res.end('{"docs":[],"docs":['+JSON.stringify(doc)+']}');
  if (mode==='error') doc.error={reason:'PRIVATE'};
  if (mode==='wrong') doc._id='b';
  if (mode==='source') delete doc._source;
  if (mode==='redirect') return res.writeHead(302,{Location:'/never'}).end();
  res.end(JSON.stringify({docs:mode==='short'?[]:[doc]}));
});
try {
  writeFileSync(auth, [admin+' admin',reader+' read:inventory',writer+' write:inventory',
    other+' read:other',alias+' read:mirror'].join('\n')+'\n',{mode:0o600});
  cli=spawn(binary,['--data',join(dir,'data'),'--bind','127.0.0.1:0','--auth-file',auth],{stdio:['ignore','pipe','ignore']});
  const lines=createInterface({input:cli.stdout});
  const [line]=await once(lines,'line',{signal:AbortSignal.timeout(10000)});
  lines.close();
  assert.match(line,/^RustSearch listening on http:\/\/127\.0\.0\.1:[0-9]+$/);
  port=line.split(':').at(-1);
  const bulk=entries.map(([id,src])=>JSON.stringify({index:{_id:id}})+'\n'+src+'\n').join('');
  assert.equal((await call('POST','/inventory/_bulk',bulk)).errors,false);
  writeFileSync(input,data);
  assert.deepEqual(await verify(0),{expected:70,target:70,unchanged:70,changed:0,missing:0,extra:0});
  await call('GET','/_stats/docs',undefined,reader,403);
  await call('PUT','/inventory/_doc/id000','{}',reader,403);
  for (const bad of [writer,other,'','0'.repeat(64)]) await verify(1,bad);
  await call('POST','/_aliases','{"actions":[{"add":{"index":"inventory","alias":"mirror"}}]}');
  await verify(1,alias,'mirror');
  await verify(1,reader,'inventory,mirror');
  await call('PUT','/inventory/_doc/id000',entries[1][1]);
  await call('PUT','/inventory/_doc/id002',source('9223372036854775805','[2,1]'));
  await call('DELETE','/inventory/_doc/id003');
  await call('PUT','/inventory/_doc/add',source('17'),admin,201);
  assert.deepEqual(await verify(2),{expected:70,target:70,unchanged:67,changed:2,missing:1,extra:1});
  writeFileSync(input,file([]));
  assert.deepEqual(await verify(2),{expected:0,target:70,unchanged:0,changed:0,missing:0,extra:70});
  await new Promise(resolve=>stub.listen(0,'127.0.0.1',resolve));
  const local=String(stub.address().port);
  for (const invalid of [data.slice(0,-1),data.replace('5807','5806')]) {
    writeFileSync(input,invalid);
    await verify(1,reader,'inventory',local);
    assert.equal(reads,0);
  }
  for (mode of ['short','error','wrong','source','redirect','drift','duplicate','swap']) {
    writeFileSync(input,file([row('a','{"value":1}')]));
    reads=0;
    await verify(1,reader,'inventory',local);
    assert.equal(reads,mode==='drift'?2:1);
  }
  console.log('Verified scoped physical readback, exact numbers, drift and incomplete comparisons');
} finally {
  if (stub.listening) stub.close();
  if (cli?.pid && cli.exitCode===null && cli.signalCode===null) {
    cli.kill('SIGINT');
    await once(cli,'close',{signal:AbortSignal.timeout(10000)});
  }
  rmSync(dir,{recursive:true,force:true});
}
