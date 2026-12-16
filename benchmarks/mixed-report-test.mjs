import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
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
