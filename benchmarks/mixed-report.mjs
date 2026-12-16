// Recompute complete serial mixed workload runs from trusted local JSONL.
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';

function verify(samples,reported,n){
  assert.equal(samples.length,n);
  const values=samples.map(s=>{
    assert.equal(s.ok,true);
    assert.ok(Number.isFinite(s.ms)&&s.ms>=0);
    return s.ms;
  }).sort((a,b)=>a-b);
  const rank=p=>values[Math.ceil(p*n)-1];
  const stats={attempts:n,errors:0,error_pct:0,p50_ms:rank(.5),p95_ms:rank(.95),p99_ms:rank(.99)};
  assert.deepEqual(reported,stats);
  return stats;
}
function report(raw){
  const rows=raw.toString('utf8').trim().split('\n').map(JSON.parse);
  assert.equal(rows.length,24);
  const {count,digest}=rows[1];
  assert.ok(count===10000 || count===80);
  assert.match(digest,/^[0-9a-f]{64}$/);
  const n=count===80?40:400;
  const sizes={search:n*.6,search_then_get:n*.15,get:n*.25,update:4,update_visibility:4,delete:4,delete_visibility:4};
  const runs=[];
  for(let i=0;i<6;i++){
    const round=1+Math.floor(i/2);
    const engine=[0,3,4].includes(i)?'rustsearch':'opensearch';
    const group=rows.slice(i*4,i*4+4);
    assert.deepEqual(group.map(r=>r.phase),['startup','build','mixed','resources']);
    for(const row of group)assert.ok(row.engine===engine && row.round===round);
    const [start,build,mixed,usage]=group;
    assert.equal(build.digest,digest);
    assert.equal(build.count,count);
    assert.equal(build.source_bytes,count*2752);
    assert.equal(mixed.count,count);
    assert.equal(mixed.live,count-4);
    assert.equal(mixed.samples.length,n+16);
    const operations={};
    for(const [op,size] of Object.entries(sizes)){
      operations[op]=verify(mixed.samples.filter(r=>r.operation===op),mixed.by_operation[op],size);
    }
    const reads=verify(mixed.samples.filter(r=>['search','get','search_then_get'].includes(r.operation)),mixed.reads,n);
    for(const v of [build.build_ms,mixed.read_elapsed_ms,mixed.server_cpu_s,usage.peakServer,usage.peakClient,usage.stopped_data_bytes]){
      assert.ok(Number.isFinite(v)&&v>0);
    }
    assert.equal(build.documents_s,count*1000/build.build_ms);
    assert.equal(mixed.reads_s,n*1000/mixed.read_elapsed_ms);
    runs.push({engine,round,version:start.version,build_ms:build.build_ms,reads_s:mixed.reads_s,
      cpu_s:mixed.server_cpu_s,peak_server_bytes:usage.peakServer,peak_client_bytes:usage.peakClient,
      stopped_bytes:usage.stopped_data_bytes,reads,operations});
  }
  return {raw_sha256:createHash('sha256').update(raw).digest('hex'),count,digest,runs};
}

try{
  const chunks=[];
  let bytes=0;
  for await(const chunk of process.stdin){
    bytes+=chunk.length;
    assert.ok(bytes<=2*1024*1024);
    chunks.push(chunk);
  }
  console.log(JSON.stringify(report(Buffer.concat(chunks))));
}catch{
  console.error('Incomplete or inconsistent mixed workload report');
  process.exitCode=1;
}
