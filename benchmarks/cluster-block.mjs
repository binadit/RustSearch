// A write block in a local group: it holds on every member, through a change
// of leader, a state transfer and a restart. Starts three disposable processes.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {chmodSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {setTimeout as delay} from 'node:timers/promises';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32', 'Usage: node benchmarks/cluster-block.mjs BINARY (Unix only)');
const root = mkdtempSync(join(tmpdir(), 'rustsearch-block-'));
const freePort = () => new Promise(done => {
  const server = createServer();
  server.listen(0, '127.0.0.1', () => {
    const {port} = server.address();
    server.close(() => done(port));
  });
});
const ids = [1, 2, 3], ports = {}, children = {};
for (const id of ids) ports[id] = {http: await freePort(), peer: await freePort()};
const group = randomBytes(16).toString('hex'), secret = randomBytes(24).toString('hex');
async function start(id) {
  const file = join(root, `${id}.json`);
  writeFileSync(file, JSON.stringify({group, id, secret, retain: 4,
    members: ids.map(other => ({id: other, http: `127.0.0.1:${ports[other].http}`, peer: `127.0.0.1:${ports[other].peer}`}))}), {mode: 0o600});
  chmodSync(file, 0o600);
  const child = children[id] = spawn(resolve(binary), ['--data', join(root, `data-${id}`), '--bind', `127.0.0.1:${ports[id].http}`, '--cluster', file],
    {stdio: ['ignore', 'pipe', 'inherit']});
  await new Promise((done, fail) => {
    child.stdout.once('data', done);
    child.once('close', () => fail(new Error(`member ${id} stopped`)));
  });
}
async function call(id, method, path, body, type = 'application/json') {
  const response = await fetch(`http://127.0.0.1:${ports[id].http}${path}`, {
    method, body, redirect: 'error', headers: {'content-type': type}, signal: AbortSignal.timeout(120000)
  });
  return {status: response.status, data: await response.json()};
}
const status = async id => (await call(id, 'GET', '/_rustsearch/replication')).data;
async function until(check, what, ms) {
  const end = performance.now() + ms;
  while (performance.now() < end) {
    const value = await check().catch(() => undefined);
    if (value) return value;
    await delay(200);
  }
  assert.fail(`timed out: ${what}`);
}
const leader = () => until(async () => {
  for (const id of ids) if ((await status(id).catch(() => ({}))).role === 'leader') return id;
}, 'a leader', 60000);
// Setup writes and administration are offered again while no leader accepts.
const settle = (...request) => until(async () => {
  const reply = await call(await leader(), ...request);
  return reply.status !== 503 && reply;
}, 'an answer from a leader', 60000);
const stop = async id => {
  const closed = new Promise(done => children[id].once('close', done));
  children[id].kill('SIGKILL');
  await closed;
};
const blocked = async id => (await call(id, 'GET', '/items/_settings')).data.items.settings.index.blocks?.write === 'true';
const everywhere = (want, members = ids) => until(async () => (await Promise.all(members.map(blocked))).every(state => state === want), `block ${want}`, 60000);
const level = () => until(async () => {
  const all = await Promise.all(ids.map(status));
  return all.every(({applied, last}) => applied === last && applied === all[0].applied);
}, 'equal positions', 60000);
const documents = async id => (await call(id, 'POST', '/items/_search', JSON.stringify({size: 1000, sort: [{n: 'asc'}, {_id: 'asc'}]}))).data.hits;
async function refused() {
  const single = await settle('PUT', '/items/_doc/late', JSON.stringify({n: 1}));
  assert.deepEqual([single.status, single.data.error.type], [403, 'cluster_block_exception']);
  const batch = await settle('POST', '/items/_bulk', '{"index":{"_id":"late"}}\n{"n":1}\n', 'application/x-ndjson');
  assert.deepEqual([batch.status, batch.data.items[0].index.status], [200, 403]);
}

try {
  for (const id of ids) await start(id);
  assert.equal((await settle('PUT', '/items', JSON.stringify({mappings: {properties: {n: {type: 'long'}}}}))).status, 200);
  for (let round = 0; round < 3; round++) {
    // Writers race with the block. Nothing may land once it is confirmed.
    let active = true;
    const landed = [];
    const writers = [0, 1, 2].map(async writer => {
      const at = await leader();
      for (let n = 0; active; n++) {
        const id = `r${round}-${writer}-${n}`;
        const {status, data} = await call(at, 'PUT', `/items/_doc/${id}`, JSON.stringify({n}));
        if (status === 201) landed.push(id);
        else if (status === 403 && data.error.type === 'cluster_block_exception') return;
        else assert.ok(status === 429 || status === 503, `unexpected ${status}`);
      }
    });
    await delay(1000);
    const reply = await settle('PUT', '/items/_block/write');
    assert.deepEqual([reply.status, reply.data.indices], [200, [{name: 'items', blocked: true}]]);
    const limit = delay(30000, 'late', {ref: false}), frozen = landed.length;
    assert.notEqual(await Promise.race([Promise.all(writers), limit]), 'late', 'writers were not refused');
    active = false;
    assert.ok(frozen > 0);
    assert.ok(landed.length - frozen <= 3, 'only replies already on their way');
    await everywhere(true);
    await refused();
    for (const id of landed.slice(-3)) assert.equal((await call(await leader(), 'GET', `/items/_doc/${id}`)).status, 200);
    if (round < 2) {
      assert.equal((await settle('PUT', '/items/_settings', '{"index.blocks.write":false}')).status, 200);
      await everywhere(false);
    }
  }
  await level();
  const before = await documents(1);
  // The next leader keeps the block, and so does the old one on its return.
  const first = await leader();
  const other = ids.find(id => id !== first);
  const elsewhere = await call(other, 'PUT', '/items/_settings', '{"index.blocks.write":false}');
  assert.equal(elsewhere.status, 503, 'only the leader changes a block');
  await stop(first);
  await refused();
  await start(first);
  await level();
  await everywhere(true);
  for (const id of ids) assert.deepEqual(await documents(id), before);
  // A member that missed a removal and a new block adopts both by transfer.
  const absent = ids.find(id => id !== first), rest = ids.filter(id => id !== absent);
  await stop(absent);
  assert.equal((await settle('PUT', '/items/_settings', '{"index.blocks.write":null}')).status, 200);
  await everywhere(false, rest);
  for (let n = 0; n < 40; n++) assert.equal((await settle('PUT', `/items/_doc/after-${n}`, JSON.stringify({n}))).status, 201);
  assert.equal((await settle('PUT', '/items/_block/write')).status, 200);
  await everywhere(true, rest);
  await start(absent);
  await until(async () => (await status(absent)).adopted > 0, 'the transfer', 60000);
  await level();
  await everywhere(true);
  await refused();
  const later = await documents(1);
  assert.equal(later.total.value, before.total.value + 40);
  for (const id of ids) assert.deepEqual(await documents(id), later);
  // A restart of all three keeps it as well.
  await Promise.all(ids.map(stop));
  for (const id of ids) await start(id);
  await refused();
  await everywhere(true);
  assert.equal((await settle('PUT', '/items/_settings', '{"index.blocks.write":false}')).status, 200);
  assert.equal((await settle('PUT', '/items/_doc/late', '{"n":1}')).status, 201);
  console.log(`Group write block passed: 3 races, ${later.total.value} documents, a change of leader, a state transfer and a full restart`);
} finally {
  await Promise.all(Object.values(children).filter(child => child.exitCode === null && child.signalCode === null).map(child => {
    const closed = new Promise(done => child.once('close', done));
    child.kill('SIGKILL');
    return closed;
  }));
  rmSync(root, {recursive: true, force: true});
}
