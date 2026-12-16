import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {readFileSync} from 'node:fs';
const raw=readFileSync(process.argv[2],'utf8');
function run(input,code){
  const child=spawnSync(process.execPath,['benchmarks/mixed-report.mjs'],{input,encoding:'utf8',timeout:5000});
  assert.equal(child.status,code);
  if(code)assert.equal(child.stdout,'');
  else assert.equal(JSON.parse(child.stdout).runs.length,6);
}
run(raw,0);
for(const mutate of [
  rows=>rows.pop(),
  rows=>rows[2].samples.pop(),
  rows=>rows[2].by_operation.search.p95_ms++,
  rows=>rows[6].samples[0].ok=false,
  rows=>rows[1].digest='0'.repeat(64),
  rows=>rows[14].round=4,
  rows=>rows[3].peakServer=-1,
  rows=>rows[2].reads_s++,
  rows=>rows[6].samples[0].ms=-1
]){
  const rows=raw.trim().split('\n').map(JSON.parse);
  mutate(rows);
  run(rows.map(row=>JSON.stringify(row)).join('\n'),1);
}
console.log('Mixed workload evidence and nine malformed reports checked.');

const hash=createHash('sha256').update(raw).digest('hex');
function compare(mutate,code,expectedHash=hash){
  const rows=raw.trim().split('\n').map(JSON.parse);
  mutate(rows);
  const input=rows.map(row=>JSON.stringify(row)).join('\n')+'\n';
  const child=spawnSync(process.execPath,['benchmarks/mixed-report.mjs','--compare',process.argv[2],expectedHash],
    {input,encoding:'utf8',timeout:5000});
  assert.equal(child.status,code);
  if(code===1)assert.equal(child.stdout,'');
  else assert.equal(JSON.parse(child.stdout).gate.proceed,code===0);
}
compare(rows=>{rows[2].samples[0].ok=false},1);
compare(rows=>{for(const r of rows)if(r.phase==='build')r.digest='a'.repeat(64)},1);
if(JSON.parse(raw.split('\n')[1]).count===10000){
  compare(()=>{},1);
  function shift(rows,rounds,value){
    for(const row of rows.filter(r=>r.phase==='mixed' && r.engine==='rustsearch' && rounds.includes(r.round))){
      const samples=row.samples.filter(r=>r.operation==='update');
      for(const sample of samples)sample.ms=value;
      Object.assign(row.by_operation.update,{p50_ms:value,p95_ms:value,p99_ms:value});
    }
  }
  compare(rows=>shift(rows,[1,2,3],0),1,'0'.repeat(64));
  compare(rows=>shift(rows,[1,2,3],0),0);
  compare(rows=>shift(rows,[1],999999),0);
  compare(rows=>shift(rows,[1,3],999999),2);
  function setSearch(rows,ms){
    for(const r of rows)if(r.phase==='mixed' && r.engine==='rustsearch' && r.round===1){
      for(const s of r.samples)if(['search','search_then_get','get'].includes(s.operation))s.ms=ms;
      for(const stats of [r.reads,r.by_operation.search,r.by_operation.search_then_get,r.by_operation.get]){
        Object.assign(stats,{p50_ms:ms,p95_ms:ms,p99_ms:ms});
      }
    }
  }
  compare(rows=>setSearch(rows,80),0);
  compare(rows=>setSearch(rows,80.01),2);
}else compare(()=>{},1);
console.log('Mixed comparison gate checks passed.');
