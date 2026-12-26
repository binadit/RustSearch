// Snapshots taken by the leader of a local write group, restored on a
// standalone server. Checks writes at the same moment, a leader without a
// majority, a leader that was replaced while it was paused, and the next
// leader. The last one then fills a new group. Starts its own processes.
import assert from 'node:assert/strict';
import {spawn, spawnSync} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {setTimeout as delay} from 'node:timers/promises';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32', 'Usage: node benchmarks/cluster-snapshots.mjs BINARY (Unix only)');
const root = mkdtempSync(join(tmpdir(), 'rustsearch-group-snapshots-'));
const backups = join(root, 'backups');
mkdirSync(backups);
const freePort = () => new Promise(done => {
  const server = createServer();
  server.listen(0, '127.0.0.1', () => {
    const {port} = server.address();
    server.close(() => done(port));
  });
});
const ids = [1, 2, 3], ports = {}, children = {};
for (const id of ids) ports[id] = {http: await freePort(), peer: await freePort()};
let group = randomBytes(16).toString('hex'), set = 'data';
const secret = randomBytes(24).toString('hex');
async function start(id) {
  const file = join(root, `${id}.json`);
  writeFileSync(file, JSON.stringify({group, id, secret, retain: 4,
    members: ids.map(other => ({id: other, http: `127.0.0.1:${ports[other].http}`, peer: `127.0.0.1:${ports[other].peer}`}))}), {mode: 0o600});
  chmodSync(file, 0o600);
  const child = children[id] = spawn(resolve(binary), ['--data', join(root, `${set}-${id}`), '--bind', `127.0.0.1:${ports[id].http}`, '--cluster', file, '--backup-root', backups],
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
const level = () => until(async () => {
  const all = await Promise.all(ids.map(status));
  return all.every(({applied, last}) => applied === last && applied === all[0].applied);
}, 'equal positions', 60000);
const documents = async (id, index = 'items') => new Map((await call(id, 'POST', `/${index}/_search`, JSON.stringify({size: 10000, sort: [{n: 'asc'}, {_id: 'asc'}], version: true, seq_no_primary_term: true}))).data.hits.hits
  .map(({_id, _version, _seq_no, _source}) => [_id, {_version, _seq_no, _source}]));
const snapshot = (id, name) => call(id, 'PUT', `/_snapshot/group/${name}?wait_for_completion=true`, '{"indices":"items"}');
const others = id => ids.filter(other => other !== id);
const signal = (list, name) => list.forEach(id => children[id].kill(name));

try {
  for (const id of ids) await start(id);
  assert.equal((await settle('PUT', '/items', JSON.stringify({mappings: {properties: {n: {type: 'long'}}}}))).status, 200);
  // Every member may lead later, so each one knows the same repository.
  for (const id of ids) assert.equal((await call(id, 'PUT', '/_snapshot/group', '{"type":"fs","settings":{"location":"group"}}')).status, 200);
  assert.equal((await settle('PUT', '/items/_doc/first', '{"n":-1}')).status, 201);

  // 1. Writes go on while the leader takes five snapshots.
  const first = await leader();
  const landed = new Set(['first']), known = {};
  let active = true;
  const writers = [0, 1, 2].map(async writer => {
    for (let n = 0; active; n++) {
      const id = `${writer}-${n}`;
      const {status} = await call(first, 'PUT', `/items/_doc/${id}`, JSON.stringify({n}));
      if (status === 201) landed.add(id);
      else assert.ok(status === 429 || status === 503, `unexpected ${status}`);
    }
  });
  for (let round = 0; round < 5; round++) {
    await delay(300);
    const before = [...landed];
    const reply = await until(async () => {
      const result = await snapshot(first, `s${round}`);
      return ![429, 503].includes(result.status) && result;
    }, 'a snapshot', 60000);
    assert.equal(reply.status, 200, JSON.stringify(reply.data));
    known[`s${round}`] = before;
  }
  active = false;
  await Promise.all(writers);
  await level();

  // 2. Only the leader makes one, and no member restores one.
  for (const id of others(first)) {
    const reply = await snapshot(id, 'elsewhere');
    assert.deepEqual([reply.status, reply.data.error.type], [503, 'cluster_not_leader']);
    assert.equal((await call(id, 'GET', '/_snapshot/group/s4')).status, 200);
  }
  const back = await call(first, 'POST', '/_snapshot/group/s4/_restore?wait_for_completion=true', '{"indices":"items","rename_pattern":"(.+)","rename_replacement":"copy-$1"}');
  assert.equal(back.status, 400);
  assert.equal((await call(first, 'GET', '/copy-items/_settings')).status, 404);

  // 3. A leader without a majority makes none.
  signal(others(first), 'SIGSTOP');
  const alone = await snapshot(first, 'alone');
  signal(others(first), 'SIGCONT');
  assert.equal(alone.status, 503, JSON.stringify(alone.data));
  const listed = async id => (await call(id, 'GET', '/_snapshot/group/_all')).data.snapshots.map(({snapshot: name}) => name).sort();
  assert.deepEqual(await listed(first), ['s0', 's1', 's2', 's3', 's4']);

  // 4. Nor does one that was replaced while it was paused.
  let paused = 0;
  for (let round = 0; round < 3; round++) {
    const old = await leader(), rest = others(old);
    signal([old], 'SIGSTOP');
    const next = await until(async () => {
      for (const id of rest) if ((await status(id)).role === 'leader') return id;
    }, 'the next leader', 60000);
    const id = `during-${round}`;
    await until(async () => (await call(next, 'PUT', `/items/_doc/${id}`, JSON.stringify({n: round}))).status === 201, 'a write', 60000);
    landed.add(id);
    signal([old], 'SIGCONT');
    const reply = await snapshot(old, `paused-${round}`);
    if (reply.status === 200) known[`paused-${round}`] = [...landed];
    else {
      assert.equal(reply.status, 503, JSON.stringify(reply.data));
      paused++;
    }
    await level();
  }

  // 5. The next leader goes on in the same repository, with new files only.
  const gone = await leader();
  await stop(gone);
  const last = await until(async () => {
    const id = await until(async () => {
      for (const other of others(gone)) if ((await status(other)).role === 'leader') return other;
    }, 'a leader of two', 60000);
    return (await snapshot(id, 'last')).status === 200 && id;
  }, 'a snapshot of the next leader', 60000);
  known.last = [...landed];
  const {stats} = (await call(last, 'GET', '/_snapshot/group/last/_status')).data.snapshots[0];
  assert.ok(stats.total.file_count > 0 && stats.incremental.file_count <= stats.total.file_count);
  const expected = await documents(last);
  assert.deepEqual([...expected.keys()].sort(), [...landed].sort());
  await start(gone);
  await level();
  assert.equal((await call(gone, 'GET', '/_snapshot/group/last')).status, 200);
  for (const id of ids) await stop(id);

  // 6. A server outside the group restores each of them.
  ports.reader = {http: await freePort()};
  const child = children.reader = spawn(resolve(binary), ['--data', join(root, 'reader'), '--bind', `127.0.0.1:${ports.reader.http}`, '--backup-root', backups], {stdio: ['ignore', 'pipe', 'inherit']});
  await new Promise((done, fail) => { child.stdout.once('data', done); child.once('close', () => fail(new Error('reader stopped'))); });
  assert.equal((await call('reader', 'PUT', '/_snapshot/group', '{"type":"fs","settings":{"location":"group"}}')).status, 200);
  for (const [name, minimum] of Object.entries(known)) {
    const reply = await call('reader', 'POST', `/_snapshot/group/${name}/_restore?wait_for_completion=true`, `{"indices":"items","rename_pattern":"(.+)","rename_replacement":"${name}-$1"}`);
    assert.equal(reply.status, 200, JSON.stringify(reply.data));
    const found = await documents('reader', `${name}-items`);
    for (const id of minimum) assert.deepEqual(found.get(id), expected.get(id), `${name} lacks ${id}`);
    for (const [id, document] of found) assert.deepEqual(document, expected.get(id));
    if (name === 'last') assert.equal(found.size, expected.size);
  }

  // 7. From there it fills a new empty group of three behind a router,
  // while a client goes on writing to that server.
  const began = performance.now();
  assert.equal((await call('reader', 'POST', '/_snapshot/group/last/_restore?wait_for_completion=true', '{"indices":"items"}')).status, 200);
  [group, set] = [randomBytes(16).toString('hex'), 'next'];
  for (const id of ids) ports[id] = {http: await freePort(), peer: await freePort()};
  for (const id of ids) await start(id);
  ports.router = {http: await freePort()};
  const from = join(root, 'from.txt'), to = join(root, 'to.txt');
  writeFileSync(from, `shard 0 127.0.0.1:${ports.reader.http}\n`);
  writeFileSync(to, `shard 0 ${ids.map(id => `127.0.0.1:${ports[id].http}`).join(' ')}\n`);
  const router = children.router = spawn(resolve(binary), ['--route', to, '--bind', `127.0.0.1:${ports.router.http}`], {stdio: ['ignore', 'pipe', 'inherit']});
  await new Promise((done, fail) => { router.stdout.once('data', done); router.once('close', () => fail(new Error('router stopped'))); });
  await call('reader', 'PUT', '/items/_doc/after-the-snapshot', '{"n":7}');
  await leader();
  const copy = spawnSync(process.execPath, ['tools/reshard.mjs', from, to, String(ports.router.http), 'items', 'n', '--live'], {encoding: 'utf8', timeout: 120000});
  assert.equal(copy.status, 0, copy.stderr);
  assert.equal(JSON.parse(copy.stdout).documents, expected.size + 1);
  await level();
  const took = Math.round(performance.now() - began);
  // Versions and sources arrive, revisions are new.
  const plain = found => [...found].map(([id, {_version, _source}]) => [id, _version, _source]);
  const origin = plain(await documents('reader'));
  assert.equal(origin.length, expected.size + 1);
  for (const id of ids) assert.deepEqual(plain(await documents(id)), origin);
  assert.equal((await call('reader', 'PUT', '/items/_doc/late', '{"n":1}')).status, 403);
  assert.equal((await call(await leader(), 'PUT', '/items/_doc/late', '{"n":1}')).status, 201);
  console.log(`A new group was filled from a snapshot in ${took} ms`);
  console.log(`Group snapshots passed: ${Object.keys(known).length} restored beside the group, ${landed.size} documents, 5 during writes, a leader without a majority, ${paused} of 3 replaced leaders refused and a change of leader`);
} finally {
  await Promise.all(Object.values(children).filter(child => child.exitCode === null && child.signalCode === null).map(child => {
    const closed = new Promise(done => child.once('close', done));
    child.kill('SIGKILL');
    return closed;
  }));
  rmSync(root, {recursive: true, force: true});
}
