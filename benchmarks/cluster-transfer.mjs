// Measure how long a member that missed many documents takes to adopt the
// state of its group, first from nothing and then from its own older copy. Starts three disposable loopback processes.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {chmodSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {setTimeout as delay} from 'node:timers/promises';

const [binary, count = '20000', other = binary, ...extra] = process.argv.slice(2), total = Number(count);
assert.ok(binary && extra.length === 0 && Number.isInteger(total) && total >= 1000 && total <= 2000000 && process.platform !== 'win32',
  'Usage: node benchmarks/cluster-transfer.mjs BINARY [DOCUMENTS from 1000 to 2000000 [BINARY_OF_THE_OTHER_MEMBERS]] (Unix only)');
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
  const child = children[id] = spawn(resolve(id === 1 ? binary : other), ['--data', join(root, `data-${id}`), '--bind', `127.0.0.1:${ports[id].http}`, '--cluster', file],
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
  const stop = async () => {
    const gone = new Promise(done => children[1].once('close', done));
    children[1].kill('SIGINT');
    await gone;
  };
  const {last} = await status(1);
  await stop();
  const row = n => {
    const words = Array.from({length: 20}, (_, i) => 'word' + (n * 31 + i * i * 17) % 5000);
    return JSON.stringify({t: words.join(' '), k: 'k' + n % 977, n}) + '\n';
  };
  // Far more requests than a member keeps, or the log alone would do.
  const batch = Math.min(5000, Math.ceil(total / 20));
  for (let at = 0; at < total; at += batch) {
    let body = '';
    for (let n = at; n < Math.min(total, at + batch); n++) body += JSON.stringify({index: {_id: 'd' + n}}) + '\n' + row(n);
    await write('POST', '/items/_bulk', body, 'application/x-ndjson');
  }
  const dropped = position => until(async () => {
    const others = await Promise.all([2, 3].map(status));
    return others.every(({base}) => base > position);
  }, 'the group to drop what the member missed', 60000);
  async function adopt(expected) {
    const {term} = await status(await leader()), began = performance.now();
    await start(1);
    const {reused} = await until(async () => {
      const state = await status(1);
      return state.adopted > 0 && state;
    }, 'the transfer', 60000 + total);
    const seconds = ((performance.now() - began) / 1000).toFixed(1);
    assert.equal((await call(1, 'GET', '/items/_count')).data.count, expected);
    return {reused, seconds, elections: (await status(await leader())).term - term};
  }
  await dropped(last);
  const first = await adopt(total);
  // Another version may know only complete states.
  const mixed = other !== binary;
  assert.ok(first.reused === 0 || mixed);

  // One in a hundred documents changes, one disappears and one is new.
  const position = (await status(1)).last;
  await stop();
  const changed = Math.floor(total / 100);
  for (let part = 0; part < 20; part++) {
    let body = '';
    for (let n = part; n < changed; n += 20) body += JSON.stringify({index: {_id: 'd' + n * 100}}) + '\n' + row(n + 7);
    await write('POST', '/items/_bulk', body || '{"index":{"_id":"new"}}\n{"n":1}\n', 'application/x-ndjson');
  }
  await write('POST', '/items/_bulk', '{"delete":{"_id":"d1"}}\n{"index":{"_id":"new"}}\n{"n":1}\n', 'application/x-ndjson');
  await dropped(position);
  const second = await adopt(total);
  assert.ok(second.reused === total - changed - 1 || mixed && !second.reused, `${second.reused} reused`);
  // Its answers equal those of the leader, down to every revision.
  const lead = await leader(), names = Array.from({length: 200}, (_, n) => 'd' + n * Math.floor(total / 200)).concat('d1', 'new');
  const query = JSON.stringify({size: 50, query: {match: {t: 'word31'}}, sort: [{n: 'asc'}, {_id: 'asc'}]});
  for (const [path, body] of [['/items/_mget', JSON.stringify({ids: names})], ['/items/_search', query]]) {
    const [mine, theirs] = await Promise.all([1, lead].map(async id => (await call(id, 'POST', path, body)).data));
    assert.deepEqual(mine.docs ?? mine.hits, theirs.docs ?? theirs.hits, path);
  }
  console.log(`State transfer passed: ${total} documents adopted ${first.seconds} seconds after the start of the member, ${first.elections} elections meanwhile. With ${changed} changed documents ${second.seconds} seconds, ${second.reused ?? 0} taken from its own files`);
} finally {
  await Promise.all(Object.values(children).filter(child => child.exitCode === null && child.signalCode === null).map(child => {
    const closed = new Promise(done => child.once('close', done));
    child.kill('SIGKILL');
    return closed;
  }));
  rmSync(root, {recursive: true, force: true});
}
