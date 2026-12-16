// Only called by million.mjs, which owns both disposable servers.
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {setTimeout as delay} from 'node:timers/promises';

const kinds=['product','ticket','book','sensor'];
const properties=Object.fromEntries(Object.entries({
  kind:'keyword',code:'keyword',section:'keyword',sequence:'long',revision:'long',body:'text',
  ean:'keyword',cents:'long',priority:'long',open:'boolean',author:'keyword',pages:'long',
  station:'keyword',temperature:'long'
}).map(([field,type])=>[field,{type}]));
const fragments=['waterproof hiking boots in leather and canvas ',
  'office printer offline pending technician service ',
  'a lighthouse keeper follows the northern coastline ',
  'indoor temperature sample recorded at noon '];
const marker=['boots','printer','lighthouse','temperature'];

function document(id,ean) {
  const slot=id%4, kind=kinds[slot], sequence=Math.floor(id/4);
  const fields=[
    {ean:ean(id),cents:1000+sequence},
    {priority:1+sequence%5,open:sequence%2===0},
    {author:'author'+sequence%12,pages:120+sequence%150},
    {station:'station'+sequence%13,temperature:170+sequence%80}
  ][slot];
  const row={kind,code:kind+sequence,sequence,revision:0,section:'group'+sequence%3,body:'',...fields};
  const bytes=[512,2048,8192,256][slot]-Buffer.byteLength(JSON.stringify(row));
  row.body=fragments[slot].repeat(Math.ceil(bytes/fragments[slot].length)).slice(0,bytes);
  return row;
}

function checkHits(result,total,expected) {
  assert.equal(result.timed_out,false);
  assert.equal(result._shards.failed,0);
  assert.deepEqual(result.hits.total,{value:total,relation:'eq'});
  assert.deepEqual(result.hits.hits.map(hit=>[hit._id,hit._source]),expected);
}

function stats(rows) {
  const sorted=rows.filter(v=>v.ok).map(v=>v.ms).sort((a,b)=>a-b);
  const percentile=p=>sorted[Math.ceil(p*sorted.length)-1]??null;
  const errors=rows.length-sorted.length;
  return {attempts:rows.length,errors,error_pct:errors*100/rows.length,
    p50_ms:percentile(.5),p95_ms:percentile(.95),p99_ms:percentile(.99)};
}
function grouped(rows,field) {
  return Object.fromEntries([...new Set(rows.map(r=>r[field]))].map(k=>[k,stats(rows.filter(r=>r[field]===k))]));
}

export async function mixedPass({engine,round,smoke,send,catalog,ean,guard,emit,cpu}) {
  const count=smoke?80:10000;
  const rows=new Map();
  const samples=[];
  const hash=createHash('sha256');
  const log=row=>emit({engine,round,count,...row});
  async function measure(kind,operation,fn) {
    const start=performance.now();
    const sample={kind,operation,ok:false};
    try {
      const result=await fn();
      sample.ok=true;
      return result;
    } finally {
      sample.ms=performance.now()-start;
      samples.push(sample);
      if(!sample.ok)log({phase:'failed',attempted:samples.length,errors:1,kind,operation});
    }
  }
  async function get(id) {
    const hit=await send('GET',catalog+'/_doc/'+id);
    assert.equal(hit.found,true);
    assert.equal(hit._id,id);
    assert.deepEqual(hit._source,rows.get(id));
  }
  const exact=async(id,signal)=>{
    const query={term:{code:rows.get(id).code}};
    return send('POST',catalog+'/_search',{query},signal);
  };
  async function mutate(slot,operation) {
    const kind=kinds[slot];
    const remove=operation==='delete';
    const id=String(slot+(remove?4:0));
    const before=rows.get(id);
    const after=remove?undefined:{...before,revision:1,body:before.body+' revised'};
    checkHits(await exact(id),1,[[id,before]]);
    await measure(kind,operation,async()=>{
      const reply=remove?await send('DELETE',catalog+'/_doc/'+id):
        await send('POST',catalog+'/_update/'+id,{doc:{revision:1,body:after.body}});
      assert.equal(reply._id,id);
      assert.equal(reply.result,remove?'deleted':'updated');
    });
    let polls=0;
    await measure(kind,operation+'_visibility',async()=>{
      const signal=AbortSignal.timeout(10000);
      for(;;) {
        const result=await exact(id,signal);
        polls++;
        if(remove?result.hits.total.value===0:result.hits.hits[0]?._source.revision===1) {
          checkHits(result,remove?0:1,remove?[]:[[id,after]]);
          break;
        }
        checkHits(result,1,[[id,before]]);
        await delay(25,undefined,{signal});
      }
    });
    samples.at(-1).polls=polls;
    if(remove)rows.delete(id);
    else rows.set(id,after);
  }

  async function readPhase(phase) {
    guard();
    const operations=[];
    const total=smoke?20:200;
    const offsets={search:0,search_then_get:0,get:0};
    for(let i=0;i<total;i++) {
      const bucket=i*7%20;
      const operation=bucket<12?'search':bucket<15?'search_then_get':'get';
      const slot=(offsets[operation]++ + phase*2)%4;
      const kind=kinds[slot];
      const seq=(i*17+phase*7)%(count/4-8);
      const group=Array.from({length:8},(_,j)=>String((seq+j)*4+slot))
        .filter(id=>rows.has(id)).map(id=>[id,rows.get(id)]);
      const query={bool:{must:{match:{body:marker[slot]}},
        filter:[{term:{kind}},{range:{sequence:{gte:seq,lt:seq+8}}}]}};
      const body={query,sort:[{sequence:'asc'}],size:3};
      const counts=new Map();
      for(const [,row] of group)counts.set(row.section,(counts.get(row.section)??0)+1);
      const buckets=[...counts].sort();
      if(operation==='search_then_get')body.aggs={sections:{terms:{field:'section'}}};
      operations.push(()=>measure(kind,operation,async()=>{
        if(operation==='get')return get(group[0][0]);
        const result=await send('POST',catalog+'/_search',body);
        checkHits(result,group.length,group.slice(0,3));
        if(operation==='search_then_get'){
          assert.deepEqual(result.aggregations.sections.buckets.map(b=>[b.key,b.doc_count]).sort(),buckets);
          await get(result.hits.hits[0]._id);
        }
      }));
    }
    const start=performance.now();
    for(const run of operations)await run();
    return performance.now()-start;
  }

  const createdAt=performance.now();
  const settings=engine==='opensearch'?{settings:{number_of_shards:1,number_of_replicas:0}}:{};
  assert.equal((await send('PUT',catalog,{...settings,mappings:{properties}})).acknowledged,true);
  let source_bytes=0;
  for(let base=0;base<count;base+=80) {
    if(base%800===0)guard();
    const lines=[];
    for(let j=base;j<base+80;j++) {
      const id=String(j);
      const row=document(j,ean);
      rows.set(id,row);
      const json=JSON.stringify(row);
      source_bytes+=Buffer.byteLength(json);
      lines.push(JSON.stringify({index:{_id:id}}),json);
    }
    const payload=lines.join('\n')+'\n';
    hash.update(payload);
    const bulk=await send('POST',catalog+'/_bulk?refresh=true',payload);
    assert.equal(bulk.errors,false);
    assert.equal(bulk.items.length,80);
    assert.ok(bulk.items.every(({index},j)=>index.status===201 && index._id===String(base+j)));
  }
  const verifyCount=async()=>{
    const result=await send('POST',catalog+'/_count',{query:{match_all:{}}});
    assert.equal(result._shards.failed,0);
    assert.equal(result.count,rows.size);
  };
  await verifyCount();
  const build_ms=performance.now()-createdAt;
  const digest=hash.digest('hex');
  log({phase:'build',digest,source_bytes,build_ms,documents_s:count*1000/build_ms});
  const readStart=await readPhase(0);
  for(const operation of ['update','delete'])for(let slot=0;slot<4;slot++){
    guard();
    await mutate(slot,operation);
  }
  const elapsed=readStart+await readPhase(1);
  await verifyCount();
  for(let slot=0;slot<4;slot++)await get(String(slot));
  const reads=samples.filter(r=>['search','search_then_get','get'].includes(r.operation));
  const by_operation=grouped(samples,'operation');
  const by_kind=Object.fromEntries(kinds.map(kind=>[kind,grouped(samples.filter(r=>r.kind===kind),'operation')]));
  assert.deepEqual([by_operation.search.attempts,by_operation.search_then_get.attempts,by_operation.get.attempts],
    smoke?[24,6,10]:[240,60,100]);
  log({phase:'mixed',live:rows.size,reads:stats(reads),reads_s:reads.length*1000/elapsed,
    read_elapsed_ms:elapsed,by_operation,by_kind,samples,server_cpu_s:cpu()});
  return digest;
}
