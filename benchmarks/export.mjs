// Disposable loopback fixture. The exporter itself never mutates documents.
import assert from 'node:assert/strict';
import {execFile} from 'node:child_process';
import {createHash,randomUUID} from 'node:crypto';
import {mkdtempSync,readFileSync,readdirSync,rmSync,statSync} from 'node:fs';
import {createServer} from 'node:http';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {promisify} from 'node:util';

const port=process.argv[2];
assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port)<=65535);
const dir=mkdtempSync(join(tmpdir(),'export-'));
const tool=fileURLToPath(new URL('../tools/export.mjs',import.meta.url));
const index='export-'+randomUUID();
const url='http://127.0.0.1:'+port;
const secret='PRIVATE_TEST_MARKER';
const hash=data=>createHash('sha256').update(data).digest('hex');
const cli=async (port,name,file,success)=>{
  let result;
  try {
    result=await promisify(execFile)(process.execPath,[tool,String(port),name,join(dir,file)],
      {timeout:30000,env:{RUSTSEARCH_TOKEN:secret}});
  } catch (e) {
    assert.equal(e.code,1);
    result=e;
  }
  assert.ok(!result.stdout.includes(secret) && !result.stderr.includes(secret));
  if (success) {
    assert.equal(result.stderr,'');
    return JSON.parse(result.stdout);
  }
  assert.equal(result.stdout,'');
  assert.equal(result.stderr,'Export failed. Check source, limits and output location.\n');
};
async function call(method,path,body) {
  const response=await fetch(url+'/'+index+path,{method,body,redirect:'error',signal:AbortSignal.timeout(10000),
    headers:{'content-type':path.startsWith('/_bulk')?'application/x-ndjson':'application/json'}});
  assert.ok(response.ok,method+' fixture '+response.status);
  return response.json();
}
const shards={total:1,successful:1,failed:0,skipped:0};
let mode,closed,page,requests;
const stub=createServer(async (req,res)=>{
  assert.equal(req.headers.authorization,undefined);
  requests++;
  for await (const _ of req) { /* drain */ }
  const reply=body=>res.end(JSON.stringify(body));
  if (req.url==='/'+index+'/_mapping') {
    if (mode==='redirect') return res.writeHead(302,{Location:'/never'}).end();
    return reply({[mode==='alias'?'other':index]:{mappings:mode==='filtered'?{_source:{excludes:[secret]}}:{}}});
  }
  if (req.url.startsWith('/'+index+'/_search/point_in_time?')) {
    assert.equal(req.method,'POST');
    return reply({pit_id:mode==='all'?'_all':secret,_shards:shards});
  }
  if (req.url==='/_search/point_in_time') {
    assert.equal(req.method,'DELETE');
    closed++;
    return reply({pits:[{successful:mode!=='close',pit_id:secret}]});
  }
  assert.equal(req.url,'/_search');
  assert.equal(req.method,'POST');
  page++;
  const hit={_index:index,_id:'a',sort:['a'],_source:{n:1}};
  if (mode==='no-source') delete hit._source;
  if (mode==='different-index') hit._index='other';
  if (mode==='oversized') hit._source={s:'a'.repeat(1024*1024)};
  const response={pit_id:secret,timed_out:mode==='timeout',_shards:{...shards,failed:Number(mode==='shards')},
    hits:{total:{value:mode==='short'||mode==='duplicate'?2:1,relation:mode==='inexact'?'gte':'eq'},
      hits:page===1||mode==='duplicate'?[hit]:[]}};
  if (mode==='repeated' && page===1) return res.end(JSON.stringify(response).replace('{"n":1}','{"n":2,"n":1}'));
  if (mode==='broken' && page===2) return res.end('{'+secret);
  reply(response);
});
await new Promise(resolve=>stub.listen(0,'127.0.0.1',resolve));
try {
  const file=join(dir,'verified');
  const fake=stub.address().port;
  for (mode of ['redirect','alias','filtered','timeout','inexact','shards','different-index','no-source',
    'short','duplicate','broken','close','oversized','all','repeated']) {
    closed=page=requests=0;
    await cli(fake,index,'unpublished',false);
    assert.deepEqual(readdirSync(dir),[]);
    assert.equal(closed,['redirect','alias','filtered','all'].includes(mode)?0:1);
    if (mode==='redirect') assert.equal(requests,1);
  }
  requests=0;
  await cli(fake,'foo,bar','unpublished',false);
  assert.equal(requests,0);
  await call('PUT','',JSON.stringify({settings:{number_of_shards:2,number_of_replicas:0},
    mappings:{properties:{low:{type:'long'},high:{type:'long'},text:{type:'keyword'}}}}));
  try {
    const empty=await cli(port,index,'empty',true);
    assert.deepEqual(empty,{format:'rustsearch-export-v1',count:0,sha256:hash('')});
    assert.equal(readFileSync(join(dir,'empty'),'utf8'),JSON.stringify(empty)+'\n');
    const source='{"low":-9223372036854775808,"high":9223372036854775807,"text":"café 🚲"}';
    const ids=Array.from({length:259},(_,i)=>'id-'+String(i).padStart(3,'0'));
    const bulk=ids.map(id=>JSON.stringify({index:{_id:id}})+'\n'+source+'\n').join('');
    assert.equal((await call('POST','/_bulk?refresh=true',bulk)).errors,false);
    await call('DELETE','/_doc/'+ids.pop()+'?refresh=true');
    const summary=await duringExport(async ()=>{
      await call('DELETE','/_doc/'+ids[200]);
      await call('PUT','/_doc/'+ids[201],source.replace('5807','5806'));
      await call('PUT','/_doc/id-new?refresh=true',source);
      await call('POST','/_refresh');
      assert.equal((await call('GET','/_count')).count,258);
    });
    assert.equal(statSync(file).mode&0o777,0o600);
    const raw=readFileSync(file,'utf8');
    const lines=raw.trimEnd().split('\n');
    const manifest=JSON.parse(lines.pop());
    assert.deepEqual(manifest,summary);
    assert.equal(manifest.format,'rustsearch-export-v1');
    assert.equal(manifest.count,ids.length);
    assert.equal(lines.length,ids.length);
    assert.equal(manifest.sha256,hash(lines.join('\n')+'\n'));
    for (const [i,id] of ids.entries()) {
      assert.equal(lines[i],`{"_id":"${id}","_source":${source},"sha256":"${hash(source)}"}`);
    }
    await cli(port,index,'verified',false);
    assert.equal(raw,readFileSync(file,'utf8'));
    assert.deepEqual(readdirSync(dir).sort(),['empty','verified']);
    await cli(port,index,'after',true);
    const compare=fileURLToPath(new URL('../tools/compare-exports.mjs',import.meta.url));
    await assert.rejects(promisify(execFile)(process.execPath,[compare,file,join(dir,'after')]),error=>{
      assert.equal(error.code,2);
      assert.equal(error.stderr,'');
      assert.deepEqual(JSON.parse(error.stdout),{unchanged:256,changed:1,removed:1,added:1});
      return true;
    });
    if (process.argv[3]==='--transfer') await (await import('./transfer.mjs')).transfer(dir);
    console.log('Verified two PITs with one deletion, one addition and one changed i64');
    console.log('Verified PIT export, exact i64 values, hashes, total and fail-closed publication');
  } finally { await call('DELETE',''); }
} finally {
  stub.close();
  rmSync(dir,{recursive:true,force:true});
}

// Pause exactly between requests, without timing assumptions or changes
// to the exporter. Only the fixture's own PIT may pass this loopback server.
async function duringExport(mutate) {
  let pit, pages=0, changed=false, closed=false, failure;
  const open='/'+index+'/_search/point_in_time?keep_alive=30s';
  const bridge=createServer(async (req,res)=>{
    try {
      assert.equal(req.headers.authorization,undefined);
      assert.equal(closed,false);
      let body='';
      for await (const chunk of req) {
        body+=chunk;
        assert.ok(body.length<=1024*128);
      }
      const route=req.method+' '+req.url;
      if (route==='POST /_search') {
        assert.ok(pit);
        const query=JSON.parse(body);
        assert.equal(query.pit.id,pit);
        if (pages===1) {
          assert.deepEqual(query.search_after,['id-127']);
          await mutate();
          changed=true;
        }
      } else if (route==='DELETE /_search/point_in_time') {
        assert.ok(pit);
        assert.deepEqual(JSON.parse(body),{pit_id:[pit]});
        closed=true;
      } else {
        assert.equal(pit,undefined);
        assert.ok(route==='GET /'+index+'/_mapping' || route==='POST '+open);
        assert.equal(body,'');
      }
      const response=await fetch(url+req.url,{method:req.method,body:body||undefined,
        headers:{'content-type':'application/json'},redirect:'error',signal:AbortSignal.timeout(10000)});
      assert.equal(response.status,200);
      const raw=await response.text();
      const data=JSON.parse(raw);
      if (route==='POST '+open || route==='POST /_search') {
        pit=data.pit_id??pit;
        assert.ok(typeof pit==='string' && pit && pit!=='_all');
        if (route==='POST /_search') {
          assert.equal(data.hits.hits.length,[128,128,2,0][pages++]);
        }
      }
      res.end(raw);
    } catch (error) {
      failure??=error;
      res.writeHead(500).end();
    }
  });
  await new Promise(resolve=>bridge.listen(0,'127.0.0.1',resolve));
  try {
    const summary=await cli(bridge.address().port,index,'verified',true);
    assert.ok(changed && closed && pages===4);
    return summary;
  } finally {
    bridge.close();
    if (failure) throw failure;
  }
}
