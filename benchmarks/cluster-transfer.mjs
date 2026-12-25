// Measure how long a member that missed many documents takes to adopt the
// state of its group. Starts three disposable loopback processes.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {chmodSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {setTimeout as delay} from 'node:timers/promises';

const [binary, count = '20000', ...extra] = process.argv.slice(2), total = Number(count);
assert.ok(binary && extra.length === 0 && Number.isInteger(total) && total >= 1000 && total <= 2000000 && process.platform !== 'win32',
  'Usage: node benchmarks/cluster-transfer.mjs BINARY [DOCUMENTS from 1000 to 2000000] (Unix only)');
const root = mkdtempSync(join(tmpdir(), 'rustsearch-transfer-'));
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
const write = (...request) => until(async () => {
  const reply = await call(await leader(), ...request);
  return reply.status === 200 && !reply.data.errors || reply.data.error?.type === 'resource_already_exists_exception';
}, 'a write', 180000);

try {
  for (const id of ids) await start(id);
  await write('PUT', '/items', JSON.stringify({mappings: {properties: {t: {type: 'text'}, k: {type: 'keyword'}, n: {type: 'long'}}}}));
  const {last} = await status(1), gone = new Promise(done => children[1].once('close', done));
  children[1].kill('SIGINT');
  await gone;
  // Far more requests than a member keeps, or the log alone would do.
  const batch = Math.min(5000, Math.ceil(total / 20));
  for (let at = 0; at < total; at += batch) {
    let body = '';
    for (let n = at; n < Math.min(total, at + batch); n++) {
      const words = Array.from({length: 20}, (_, i) => 'word' + (n * 31 + i * i * 17) % 5000);
      body += JSON.stringify({index: {_id: 'd' + n}}) + '\n' + JSON.stringify({t: words.join(' '), k: 'k' + n % 977, n}) + '\n';
    }
    await write('POST', '/items/_bulk', body, 'application/x-ndjson');
  }
  await until(async () => {
    const others = await Promise.all([2, 3].map(status));
    return others.every(({base}) => base > last);
  }, 'the group to drop what the member missed', 60000);
  const {term} = await status(await leader()), began = performance.now();
  await start(1);
  await until(async () => (await status(1)).adopted > 0, 'the transfer', 60000 + total);
  const seconds = (performance.now() - began) / 1000;
  assert.equal((await call(1, 'GET', '/items/_count')).data.count, total);
  const later = await status(await leader());
  console.log(`State transfer passed: ${total} documents adopted ${seconds.toFixed(1)} seconds after the start of the member, ${later.term - term} elections meanwhile`);
} finally {
  await Promise.all(Object.values(children).filter(child => child.exitCode === null && child.signalCode === null).map(child => {
    const closed = new Promise(done => child.once('close', done));
    child.kill('SIGKILL');
    return closed;
  }));
  rmSync(root, {recursive: true, force: true});
}
