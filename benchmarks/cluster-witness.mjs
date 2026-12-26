// A member of a local group whose directory is put back from an older copy
// while the leader that knew better is gone. Without a witness file the
// group loses a confirmed write, with one that member does not start.
// Starts three disposable processes, twice.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {chmodSync, cpSync, mkdirSync, mkdtempSync, renameSync, rmSync, writeFileSync} from 'node:fs';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {setTimeout as delay} from 'node:timers/promises';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32', 'Usage: node benchmarks/cluster-witness.mjs BINARY (Unix only)');
const root = mkdtempSync(join(tmpdir(), 'rustsearch-witness-'));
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
let round = 'plain';
const data = id => join(root, `${round}-${id}`);
async function start(id) {
  const file = join(root, `${id}.json`);
  writeFileSync(file, JSON.stringify({group, id, secret, retain: 4, ...(round === 'witness' ? {witness: join('witnesses', String(id))} : {}),
    members: ids.map(other => ({id: other, http: `127.0.0.1:${ports[other].http}`, peer: `127.0.0.1:${ports[other].peer}`}))}), {mode: 0o600});
  chmodSync(file, 0o600);
  const child = children[id] = spawn(resolve(binary), ['--data', data(id), '--bind', `127.0.0.1:${ports[id].http}`, '--cluster', file],
    {stdio: ['ignore', 'pipe', 'pipe']});
  let notes = '';
  child.stderr.on('data', text => { notes += text; });
  await new Promise((done, fail) => {
    child.stdout.once('data', done);
    child.once('close', () => fail(new Error(`member ${id} stopped: ${notes}`)));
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
const documents = async id => (await call(id, 'POST', '/items/_search', JSON.stringify({size: 10000, sort: [{n: 'asc'}, {_id: 'asc'}], version: true}))).data.hits.hits
  .map(({_id, _version, _source}) => [_id, _version, _source.n]);
const without = (...gone) => ids.filter(id => !gone.includes(id));
const leads = members => until(async () => {
  for (const id of members) if ((await status(id).catch(() => ({}))).role === 'leader') return id;
}, 'a leader', 60000);

try {
  mkdirSync(join(root, 'witnesses'));
  const outcome = {};
  let restarts = 0;
  for (round of ['plain', 'witness']) {
    for (const id of ids) await start(id);
    assert.equal((await settle('PUT', '/items', JSON.stringify({mappings: {properties: {n: {type: 'long'}}}}))).status, 200);
    const landed = new Set();
    const add = async (at, id, n) => {
      const {status} = await call(at, 'PUT', `/items/_doc/${id}`, JSON.stringify({n}));
      if (status === 201 || status === 200) landed.add(id);
      return status;
    };

    // Kills at random moments under writes must never look like an old copy.
    if (round === 'witness') {
      for (let kill = 0; kill < 12; kill++) {
        const at = await leader();
        let active = true;
        const writer = (async () => {
          for (let n = 0; active; n++) await add(at, `k${kill}-${n}`, n).catch(() => 0);
        })();
        await delay(50 + Math.random() * 400);
        // Every third time all of them at once.
        const victims = kill % 3 === 2 ? ids : [kill % 3 === 0 ? at : ids.find(id => id !== at)];
        await Promise.all(victims.map(stop));
        active = false;
        await writer;
        for (const id of victims) await start(id);
        restarts += victims.length;
        await level();
      }
      const all = await Promise.all(ids.map(documents));
      assert.deepEqual(all[1], all[0]);
      assert.deepEqual(all[2], all[0]);
      for (const id of landed) assert.ok(all[0].some(([found]) => found === id), `${id} is lost`);
    }

    // One member holds an old copy, and the last write is on it and the
    // leader only.
    await until(async () => (await add(await leader(), 'early', 1)) === 201, 'a write', 60000);
    await level();
    const [copied] = without(await leader());
    await stop(copied);
    cpSync(data(copied), data(copied) + '-copy', {recursive: true});
    await start(copied);
    await level();
    // On a busy machine the lead can move without a fault.
    const first = await until(async () => {
      const at = await leader();
      if (at !== copied) return at;
      await stop(copied);
      await leads(without(copied));
      await start(copied);
      await level();
    }, 'another leader than the copied member', 60000);
    const [behind] = without(first, copied);
    await stop(behind);
    await until(async () => [200, 201].includes(await add(first, 'confirmed', 2)), 'the confirmed write', 60000);
    await Promise.all([stop(first), stop(copied)]);
    renameSync(data(copied), data(copied) + '-current');
    renameSync(data(copied) + '-copy', data(copied));
    await start(behind);
    const refusal = await start(copied).then(() => '', error => error.message);
    if (round === 'plain') {
      assert.equal(refusal, '');
      const next = await leads([copied, behind]);
      outcome.lost = !(await documents(next)).some(([id]) => id === 'confirmed');
      assert.ok(outcome.lost, 'expected the known loss without a witness');
    } else {
      assert.match(refusal, /older than what this member confirmed/);
      await delay(3000);
      assert.equal((await status(behind)).role, 'member');
      assert.equal((await call(behind, 'PUT', '/items/_doc/no', '{"n":0}')).status, 503);
      // The current directory still opens, and then nothing is lost.
      renameSync(data(copied), data(copied) + '-copy');
      renameSync(data(copied) + '-current', data(copied));
      await start(copied);
      const next = await leads([copied, behind]);
      assert.equal(next, copied);
      await until(async () => (await documents(behind)).some(([id]) => id === 'confirmed'), 'the confirmed write', 60000);
      await start(first);
      await level();
      const all = await Promise.all(ids.map(documents));
      for (const found of all) assert.deepEqual(found, all[0]);
      for (const id of landed) assert.ok(all[0].some(([found]) => found === id), `${id} is lost`);
      outcome.kept = landed.size;
    }
    await Promise.all(ids.filter(id => children[id].exitCode === null && children[id].signalCode === null).map(stop));
  }
  console.log(`Witness passed: an old copy lost a confirmed write without it and did not start with it, ${outcome.kept} confirmed writes kept, ${restarts} restarts after a kill without a false alarm`);
} finally {
  await Promise.all(Object.values(children).filter(child => child.exitCode === null && child.signalCode === null).map(child => {
    const closed = new Promise(done => child.once('close', done));
    child.kill('SIGKILL');
    return closed;
  }));
  rmSync(root, {recursive: true, force: true});
}
