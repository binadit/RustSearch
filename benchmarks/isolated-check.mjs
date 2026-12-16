// No downloads, workloads, root permissions or live cgroup required.
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {profileFor} from './isolated-profile.mjs';

for (const name of ['--run','--check','--smoke','--isolated','--isolated-0','--isolated-51m']) {
  assert.equal(profileFor(name),undefined);
}
for (const [label,count] of Object.entries({smoke:10000,'100k':100000,'1m':1000000,'10m':10000000,'25m':25000000,'50m':50000000})) {
  const name='--isolated-'+label;
  assert.equal(profileFor(name)[0],count);
  // An extra flag must fail before attempting to open a service.
  const result=spawnSync(process.execPath,['benchmarks/million.mjs','--fifty-million',name,'--run'],{encoding:'utf8',env:{}});
  assert.equal(result.status,1);
  assert.match(result.stderr,/Usage: node benchmarks\/million/);
}
for(const option of ['--check','--smoke','--isolated-10m','--isolated-50m']){
  const result=spawnSync(process.execPath,['benchmarks/million.mjs','--fifty-million',option,'--refresh-ab'],{encoding:'utf8',env:{}});
  assert.equal(result.status,1);
  assert.match(result.stderr,/Usage: node benchmarks\/million/);
}
console.log('Isolated benchmark profiles and explicit selection verified');
