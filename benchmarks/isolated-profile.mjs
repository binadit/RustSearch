// Fixed profiles only. Neither filesystem nor memory thresholds come from the environment.
import assert from 'node:assert/strict';
import {readFileSync, readdirSync, statfsSync} from 'node:fs';
import {tmpdir} from 'node:os';

const gib=1024**3;
const profiles=new Map([
  ['--isolated-smoke',[10000,1256000]],
  ['--isolated-100k',[100000,11937890]],
  ['--isolated-1m',[1000000,121377890]],
  ['--isolated-10m',[10000000,1233777890]],
  ['--isolated-25m',[25000000,3117777890]],
  ['--isolated-50m',[50000000,6257777890]]
]);
export const profileFor=option=>profiles.get(option);

export function verifyIsolation(cpuLimit=2){
  assert.ok(process.platform==='linux' && process.getuid()>0,'isolated profiles require an unprivileged Linux service');
  const read=path=>readFileSync(path,'utf8').trim();
  const group=read('/proc/self/cgroup').match(/^0::(\/system\.slice\/[a-zA-Z0-9_.-]+\.service)$/)?.[1];
  assert.ok(group,'expected a dedicated cgroup v2 system service');
  const setting=name=>read('/sys/fs/cgroup'+group+'/'+name);
  assert.equal(setting('memory.max'),String(20*gib));
  assert.equal(setting('memory.high'),String(16*gib));
  assert.equal(setting('memory.swap.max'),'0');
  assert.equal(setting('pids.max'),'256');
  const [quota,period]=setting('cpu.max').split(' ').map(Number);
  assert.ok([2,4].includes(cpuLimit) && period>0 && Number.isSafeInteger(period));
  assert.ok(quota>0 && (cpuLimit===4 ? quota===4*period : quota<=2*period));
  assert.deepEqual(readdirSync('/sys/class/net'),['lo']);
  assert.equal(tmpdir(),'/run/rsbench');
  const fs=statfsSync(tmpdir());
  assert.equal(fs.type,0x01021994);
  assert.equal(fs.blocks*fs.bsize,48*gib);
  assert.ok(read('/proc/self/mountinfo').split('\n').some(line=>line.split(' ')[4]===tmpdir()));
  const available=Number(read('/proc/meminfo').match(/^MemAvailable:\s*(\d+)/m)?.[1])*1024;
  assert.ok(available>=32*gib,'need 32 GiB of available host memory at startup');
  return ()=>{
    assert.equal(setting('memory.events').match(/^oom (\d+)/m)?.[1],'0');
    const used=Number(setting('memory.current'));
    assert.ok(used>0 && used<15*gib,'isolated service reached 15 GiB');
    return used;
  };
}
