// Exercise the real CLI with disposable grants, two indexes and no remote listener.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {once} from 'node:events';
import {chmodSync, mkdtempSync, renameSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {createInterface} from 'node:readline';

assert.ok(process.argv.length <= 3, 'Usage: node benchmarks/rotation.mjs [RUSTSEARCH_BINARY]');
const binary = process.argv[2] ?? 'target/release/rustsearch';
const grants = {admin:'admin', reader:'read:orders', monitor:'monitor'};
const keys = () => Object.fromEntries(Object.keys(grants).map(role => [role, randomBytes(32).toString('hex')]));
const old = keys(), fresh = keys();
const secrets = [...Object.values(old), ...Object.values(fresh)];
const lines = set => Object.entries(set).map(([role, token]) => token+' '+grants[role]+'\n');
const initial = lines(old).join('');
const overlap = initial + lines(fresh).join('');
// Reuse admin's ordinal and deliberately swap reader and monitor positions.
const [admin, reader, monitor] = lines(fresh);
const final = admin + monitor + reader;
const dir = mkdtempSync(join(tmpdir(), 'rotation-'));
const file = join(dir, 'grants');
function replace(text, mode=0o600) {
  const part = file+'.next';
  writeFileSync(part, text, {flag:'wx', mode:0o600});
  chmodSync(part, mode);
  renameSync(part, file);
}

let checks = 0;
async function start(test) {
  const child = spawn(binary, ['--data', join(dir,'data'), '--auth-file', file, '--bind','127.0.0.1:0'],
    {stdio:['ignore','pipe','pipe'], timeout:20000, killSignal:'SIGKILL'});
  const closed = once(child, 'close');
  let output = '';
  for (const stream of [child.stdout, child.stderr]) stream.on('data', chunk => { output += chunk; });
  try {
    if (!test) {
      const [code, signal] = await closed;
      assert.ok(code !== 0 && !signal && /auth file/.test(output) && !output.includes('listening'),
        'invalid grants must stop startup before binding');
      return;
    }
    const reader = createInterface({input:child.stdout});
    const line = await Promise.race([once(reader,'line').then(([s])=>s), closed.then(()=>'')]);
    const endpoint = /^RustSearch listening on (http:\/\/127\.0\.0\.1:[1-9]\d{0,4})$/.exec(line)?.[1];
    assert.ok(endpoint, 'missing private CLI address');
    await test(async (token, method, path, status, body) => {
      const response = await fetch(endpoint+path, {
        method, redirect:'error', signal:AbortSignal.timeout(3000),
        headers:{'content-type':'application/json', ...(token && {authorization:'Bearer '+token})},
        body:JSON.stringify(body)
      });
      const text = await response.text();
      assert.equal(response.status, status, method+' '+path+' expected '+status+' got '+response.status);
      checks++;
      return status<300 && text ? JSON.parse(text) : null;
    });
  } finally {
    if (child.exitCode===null && !child.signalCode) child.kill('SIGTERM');
    const [,signal] = await closed;
    assert.ok(!secrets.some(s=>output.includes(s)), 'private data in CLI output');
    if (test) assert.equal(signal,'SIGTERM');
  }
}

const admission = '/_rustsearch/admission';
const document = '/orders/_doc/1';
async function roles(send, {admin, reader, monitor}) {
  await send(null,'GET',document,401);
  await send(admin,'GET','/healthz',200);
  await send(admin,'GET','/private/_doc/1',200);
  assert.equal((await send(reader,'GET',document,200))._source.n,1);
  await send(reader,'GET','/private/_doc/1',403);
  await send(reader,'PUT',document,403,{n:99});
  await send(reader,'DELETE',document,403);
  await send(reader,'GET',admission,403);
  await send(reader,'POST','/orders/_search?scroll=60s',403,{});
  await send(reader,'POST','/orders/_search/point_in_time?keep_alive=60s',403);
  await send(monitor,'GET',admission,200);
  await send(monitor,'HEAD',admission,200);
  await send(monitor,'GET',document,403);
  await send(monitor,'GET','/healthz',403);
  await send(monitor,'PUT',document,403,{n:99});
}
async function absent(send, {admin, reader, monitor}) {
  await send(admin,'GET','/healthz',401);
  await send(reader,'GET',document,401);
  await send(monitor,'GET',admission,401);
}

const page = {size:1, query:{match_all:{}}, sort:[{n:'asc'},{_id:'asc'}]};
async function resume(send, token, ids, status) {
  const pit = await send(token,'POST','/_search',status,{...page,pit:{id:ids.pit}});
  const scroll = await send(token,'POST','/_search/scroll',status,{scroll_id:ids.scroll,scroll:'60s'});
  if (status===200) {
    assert.equal(pit.hits.hits[0]._id,'1');
    assert.equal(scroll.hits.hits[0]._id,'2');
    ids.scroll = scroll._scroll_id;
    assert.ok(ids.scroll);
    secrets.push(ids.scroll);
  }
}
async function open(send, token, index='orders') {
  const pit = await send(token,'POST','/'+index+'/_search/point_in_time?keep_alive=60s',200);
  const scroll = await send(token,'POST','/'+index+'/_search?scroll=60s',200,page);
  assert.ok(pit.pit_id && scroll._scroll_id);
  secrets.push(pit.pit_id,scroll._scroll_id);
  return {pit:pit.pit_id, scroll:scroll._scroll_id};
}

try {
  const began = performance.now();
  let first, previous, retained;
  replace(initial);
  await start(async send => {
    for (const index of ['orders','private']) {
      await send(old.admin,'PUT','/'+index,200,{mappings:{properties:{n:{type:'long'}}}});
      for (const n of [1,2,3]) await send(old.admin,'PUT','/'+index+'/_doc/'+n,201,{n});
    }
    await roles(send,old);
    replace(overlap);
    await absent(send,fresh);
    first = await open(send,old.admin);
    await resume(send,old.admin,first,200);
  });
  await start(async send => {
    await resume(send,old.admin,first,404);
    await roles(send,old);
    await roles(send,fresh);
    previous = await open(send,old.admin);
    retained = await open(send,fresh.admin,'private');
    await resume(send,fresh.admin,previous,404);
    await resume(send,old.admin,retained,404);
    await resume(send,fresh.reader,previous,403);
    await resume(send,fresh.monitor,previous,403);
    replace(final);
    await roles(send,old);
    await resume(send,old.admin,previous,200);
    await resume(send,fresh.admin,retained,200);
  });
  async function checkFinal(send) {
    await absent(send,old);
    await roles(send,fresh);
    await resume(send,old.admin,previous,401);
    await resume(send,fresh.admin,previous,404);
    await resume(send,fresh.admin,retained,404);
    await resume(send,fresh.admin,await open(send,fresh.admin),200);
  }
  await start(checkFinal);
  assert.ok(performance.now()-began < 55000, 'context expiry could mask the restart check');
  for (const [input,mode] of [[''],[final+admin],[admin+fresh.reader+' unknown\n'],[final,0o644]]) {
    replace(input,mode);
    await start();
  }
  replace(final);
  await start(checkFinal);
  console.log('Rotation passed: 4 starts, 4 rejected configurations, '+checks+' HTTP checks.');
} finally {
  rmSync(dir,{recursive:true,force:true});
}
