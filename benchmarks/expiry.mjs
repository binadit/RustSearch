// Run only against disposable loopback instances. Deliberately outside check.sh.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {setTimeout as delay} from 'node:timers/promises';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/expiry.mjs PORT [SECOND_PORT]');
const results=await Promise.allSettled(ports.map(async port => {
  assert.match(port,/^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port)<=65535);
  const base='http://127.0.0.1:'+port+'/expiry-'+randomUUID();
  async function send(method,path,body,status) {
    const response=await fetch(base+path,{method,headers:{'Content-Type':'application/json'},
      redirect:'error',signal:AbortSignal.timeout(15000),body:JSON.stringify(body)});
    const data=await response.json();
    assert.equal(response.status,status,method+' '+path+' on '+port);
    return data;
  }
  await send('PUT','',{mappings:{properties:{step:{type:'long'}}}},200);
  try {
    const path='/_doc/a?version_type=external&version=';
    await send('PUT',path+10,{step:1},201);
    await send('DELETE',path+11,undefined,200);
    await send('PUT',path+10,{step:2},409);
    await delay(65000);
    const recreated=await send('PUT',path+10,{step:3},201);
    assert.equal(recreated._version,10);
    assert.deepEqual((await send('GET','/_doc/a',undefined,200))._source,{step:3});
    console.log(port,'rejected stale event immediately and accepted after 65 seconds');
  } finally {
    await send('DELETE','',undefined,200);
  }
}));
for (const result of results) {
  if (result.status==='rejected') throw result.reason;
}
