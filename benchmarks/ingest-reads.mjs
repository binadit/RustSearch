// Fixed local workload. No service URL, external data or existing credentials.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {once} from 'node:events';
import {mkdtempSync,rmSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {createInterface} from 'node:readline';

assert.ok(process.argv.length<=3,'Usage: node benchmarks/ingest-reads.mjs [RUSTSEARCH_BINARY]');
const dir=mkdtempSync(join(tmpdir(),'ingest-reads-'));
const grants=join(dir,'grants');
const token=()=>randomBytes(32).toString('hex');
const writer=token(),reader=token();
const batches=10,width=256,streams=2,perStream=4;
const latencies=[];
let beforeAck=0;
const doc=rank=>({title:'Catalog item '+rank,rank});

async function run(base){
  async function request(key,method,path,body,status=200){
    const bulk=typeof body==='string';
    const response=await fetch(base+'/catalog'+path,{
      method,redirect:'error',signal:AbortSignal.timeout(10000),
      headers:{authorization:'Bearer '+key,'content-type':bulk?'application/x-ndjson':'application/json'},
      body:bulk?body:JSON.stringify(body)
    });
    assert.equal(response.status,status,method+' '+path+' returned '+response.status);
    return response.json();
  }
  async function search(){
    const result=await request(reader,'POST','/_search',{
      query:{match:{title:'catalog'}},sort:[{rank:'desc'}],size:1
    });
    assert.equal(result.timed_out,false);
    assert.equal(result._shards.failed,0);
    const {total,hits}=result.hits;
    assert.equal(total.relation,'eq');
    assert.equal(hits.length,1);
    assert.equal(hits[0]._id,String(total.value-1));
    assert.deepEqual(hits[0]._source,doc(total.value-1));
    return total.value;
  }
  await request(writer,'PUT','',{mappings:{properties:{title:{type:'text'},rank:{type:'long'}}}});
  await request(writer,'PUT','/_doc/0?refresh=true',doc(0),201);
  assert.equal(await search(),1);
  for(let batch=0;batch<batches;batch++){
    const start=1+batch*width,end=start+width;
    const lines=[];
    for(let i=start;i<end;i++)lines.push(JSON.stringify({index:{_id:String(i)}}),JSON.stringify(doc(i)));
    let acknowledged=false;
    const write=request(writer,'POST','/_bulk?refresh=true',lines.join('\n')+'\n').then(result=>{
      acknowledged=true;
      assert.equal(result.errors,false);
      assert.equal(result.items.length,width);
      result.items.forEach(({index},i)=>{
        assert.equal(index._id,String(start+i));
        assert.equal(index.status,201);
      });
    });
    async function readStream(){
      let prior=start;
      for(let i=0;i<perStream;i++){
        const t=performance.now();
        const count=await search();
        latencies.push(performance.now()-t);
        if(!acknowledged)beforeAck++;
        assert.ok(count===start || count===end,'unexpected partial batch');
        assert.ok(count>=prior,'search reader regressed');
        prior=count;
      }
    }
    await Promise.all([write,...Array.from({length:streams},readStream)]);
    assert.equal(await search(),end);
  }
  const expected=1+batches*width;
  assert.equal((await request(reader,'GET','/_count')).count,expected);
  assert.equal(latencies.length,batches*streams*perStream);
  assert.ok(beforeAck>0,'no search completed while a bulk response was outstanding');
  latencies.sort((a,b)=>a-b);
  const ms=q=>Number(latencies[Math.ceil(q*latencies.length)-1].toFixed(3));
  console.log(JSON.stringify({batches,documents:expected,searches:latencies.length,
    before_bulk_ack:beforeAck,p50_ms:ms(.5),p95_ms:ms(.95),p99_ms:ms(.99)}));
}

try{
  writeFileSync(grants,writer+' admin\n'+reader+' read:catalog\n',{mode:0o600});
  const cli=spawn(process.argv[2]??'target/debug/rustsearch',[
    '--data',join(dir,'data'),'--auth-file',grants,'--bind','127.0.0.1:0'
  ],{stdio:['ignore','pipe','ignore'],timeout:60000});
  const closed=once(cli,'close');
  try{
    const lines=createInterface({input:cli.stdout});
    const [line]=await once(lines,'line',{signal:AbortSignal.timeout(10000)});
    lines.close();
    const base=/^RustSearch listening on (http:\/\/127\.0\.0\.1:\d+)$/.exec(line)?.[1];
    assert.ok(base);
    await run(base);
  }finally{cli.kill();await closed}
}finally{rmSync(dir,{recursive:true,force:true})}
