// Unix. Start only direct children on fresh loopback data and record what
// members of a group send each other, without and with peer TLS. Needs the
// openssl command. No existing server or data directory is used.
import assert from 'node:assert/strict';
import {execFileSync, spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {chmodSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {connect, createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32',
  'Usage: node benchmarks/cluster-tls.mjs BINARY (Unix only)');
const root = mkdtempSync(join(tmpdir(), 'rustsearch-peer-tls-'));
const children = new Set();
process.on('exit', () => {
  for (const child of children) child.kill('SIGKILL');
  rmSync(root, {recursive: true, force: true});
});
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.once(signal, () => process.exit(1));
const listen = server => new Promise((done, fail) => {
  server.once('error', fail);
  server.listen(0, '127.0.0.1', () => done(server.address().port));
});
async function freePort() {
  const server = createServer(), port = await listen(server);
  await new Promise(done => server.close(done));
  return port;
}
const openssl = (...args) => execFileSync('openssl', args, {cwd: root, stdio: ['ignore', 'pipe', 'pipe']});
function authority(name) {
  openssl('req', '-x509', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:P-256', '-nodes', '-days', '2',
    '-subj', `/CN=${name}`, '-keyout', `${name}.key`, '-out', `${name}.crt`);
}
// The same commands as in docs/cluster.md.
function certificate(ca, file, id, group) {
  const name = `member-${id}.group-${group}`;
  openssl('req', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:P-256', '-nodes', '-subj', `/CN=member-${id}`,
    '-keyout', `${file}.key`, '-out', `${file}.csr`);
  writeFileSync(join(root, `${file}.ext`), `subjectAltName=DNS:${name}\n`);
  openssl('x509', '-req', '-in', `${file}.csr`, '-CA', `${ca}.crt`, '-CAkey', `${ca}.key`, '-CAcreateserial', '-days', '2',
    '-extfile', `${file}.ext`, '-out', `${file}.crt`);
  chmodSync(join(root, `${file}.key`), 0o600);
  return {cert: `${file}.crt`, key: `${file}.key`, ca: `${ca}.crt`};
}

async function until(check, what, ms = 60000) {
  const end = performance.now() + ms;
  while (performance.now() < end) {
    const value = await check().catch(() => undefined);
    if (value) return value;
    await delay(100);
  }
  assert.fail(`timed out: ${what}`);
}

async function round(tls) {
  const group = randomBytes(16).toString('hex'), secret = 'peer-secret-' + randomBytes(16).toString('hex');
  const word = 'walrus' + randomBytes(6).toString('hex');
  const field = 'field' + randomBytes(6).toString('hex');
  const label = tls ? 'tls' : 'plain';
  const ids = [1, 2, 3], ports = {};
  for (const id of ids) ports[id] = {http: await freePort(), peer: await freePort()};
  // Everybody reaches a member through a relay that keeps every byte.
  // A stranger's own greeting is its own to protect, so it is kept apart.
  const seen = [], visits = [], relays = [];
  let visiting = false;
  const held = {member: 0, magic: /^RSS[12]$/, ms: 6000, count: 0};
  for (const id of ids) {
    const relay = createServer(async socket => {
      if (held.member === id) {
        // Only a transfer starts with these bytes. Votes and heartbeats pass.
        const first = await new Promise(done => { socket.once('data', done); socket.once('close', () => done()); socket.on('error', () => {}); });
        if (!first) return;
        socket.pause();
        socket.unshift(first);
        if (held.magic.test(first.toString('latin1', 0, 4))) {
          held.count++;
          await delay(held.ms);
        }
      }
      const up = connect(ports[id].peer, '127.0.0.1');
      for (const [a, b] of [[socket, up], [up, socket]]) {
        a.on('data', data => (visiting ? visits : seen).push(data));
        a.on('error', () => {});
        a.on('close', () => b.destroy());
        a.pipe(b);
      }
    });
    ports[id].relay = await listen(relay);
    relays.push(relay);
  }
  const certificates = {};
  if (tls) {
    authority('ours');
    authority('foreign');
    for (const id of ids) certificates[id] = certificate('ours', `m${id}`, id, group);
  }
  function configure(id, tlsFiles, name = `${label}-${id}`) {
    const file = join(root, `${name}.json`);
    writeFileSync(file, JSON.stringify({group, id, secret, retain: 4, ...(tlsFiles ? {tls: tlsFiles} : {}),
      members: ids.map(other => ({id: other, http: `127.0.0.1:${ports[other].http}`,
        peer: `127.0.0.1:${other === id ? ports[other].peer : ports[other].relay}`}))}), {mode: 0o600});
    chmodSync(file, 0o600);
    return file;
  }
  async function start(id, file) {
    const child = spawn(resolve(binary), ['--data', join(root, `${label}-data-${id}`), '--bind', `127.0.0.1:${ports[id].http}`, '--cluster', file],
      {stdio: ['ignore', 'pipe', 'pipe']});
    children.add(child);
    const closed = new Promise(done => child.once('close', code => { children.delete(child); done(code); }));
    const lines = createInterface({input: child.stdout});
    const ready = await Promise.race([lines[Symbol.asyncIterator]().next().then(line => line.value), closed.then(() => undefined)]);
    lines.close();
    return {ready, async stop() { child.kill('SIGINT'); await closed; }};
  }
  async function call(id, method, path, body) {
    const response = await fetch(`http://127.0.0.1:${ports[id].http}${path}`, {
      method, redirect: 'error', signal: AbortSignal.timeout(15000),
      headers: {'content-type': 'application/json'}, body: body === undefined ? undefined : JSON.stringify(body)
    });
    return {status: response.status, data: await response.json()};
  }
  const status = async id => (await call(id, 'GET', '/_rustsearch/replication')).data;
  const leader = among => until(async () => {
    for (const id of among) if ((await status(id)).role === 'leader') return id;
  }, 'a leader');
  // A write can meet a change of leader on a busy machine.
  const write = (among, method, path, body) => until(async () => {
    const reply = await call(await leader(among), method, path, body);
    // A repeated creation can find the index of an unconfirmed first one.
    return [200, 201].includes(reply.status) || reply.data.error?.type === 'resource_already_exists_exception';
  }, `${method} ${path}`);

  const servers = {};
  for (const id of ids) {
    servers[id] = await start(id, configure(id, certificates[id]));
    assert.ok(servers[id].ready, `member ${id} did not start`);
  }
  await write(ids, 'PUT', '/items', {mappings: {properties: {[field]: {type: 'text'}, n: {type: 'long'}}}});
  await write(ids, 'PUT', '/items/_doc/first', {[field]: word, n: 0});
  // A member that falls behind the short log needs a transfer of the state.
  const behind = ids.find(id => id !== 3);
  await servers[behind].stop();
  const rest = ids.filter(id => id !== behind);
  for (let n = 1; n <= 12; n++) await write(rest, 'PUT', `/items/_doc/d${n}`, {[field]: `${word} again`, n});
  const strangers = [];
  if (tls) {
    visiting = true;
    // Valid secret and number, but no certificate, or one of another authority.
    for (const [name, files] of [['without a certificate', undefined], ['with a foreign certificate', certificate('foreign', 'f', behind, group)]]) {
      const stranger = await start(behind, configure(behind, files, `stranger-${strangers.length}`));
      assert.ok(stranger.ready, `member ${name} did not start`);
      await delay(2500);
      const own = await status(behind);
      assert.equal(own.leader, null, `member ${name} heard a leader`);
      assert.ok(own.applied < (await status(await leader(rest))).applied, `member ${name} received writes`);
      await stranger.stop();
      strangers.push(name);
    }
    const wrong = configure(behind, certificates[rest[0]], 'wrong');
    assert.equal((await start(behind, wrong)).ready, undefined, 'started with the certificate of another member');
    const heard = Buffer.concat(visits);
    assert.ok(![word, field].some(text => heard.includes(text)), 'a stranger heard content');
    assert.ok(heard.includes(secret), 'the plain stranger never spoke');
    visiting = false;
  }
  // Without TLS the relay can tell a transfer apart. Hold it far longer than
  // the time after which a member without a leader asks for votes.
  if (!tls) held.member = behind;
  const calm = await status(await leader(rest));
  servers[behind] = await start(behind, join(root, `${label}-${behind}.json`));
  assert.ok(servers[behind].ready);
  const adopted = await until(async () => {
    const own = await status(behind);
    return own.adopted > 0 && (await call(behind, 'GET', '/items/_count')).data.count === 13 ? own.adopted : 0;
  }, 'the state transfer');
  const later = await status(await leader(rest));
  for (const id of ids) await servers[id].stop();
  for (const relay of relays) relay.close();
  const traffic = Buffer.concat(seen);
  return {bytes: traffic.length, adopted, held: held.count, terms: later.term - calm.term, strangers: strangers.length,
    leaked: [secret, word, field].filter(text => traffic.includes(text)).length};
}

const [plain, tls] = await Promise.all([round(false), round(true)]);
// The recording works: without TLS the secret and the documents are in it.
assert.equal(plain.leaked, 3, 'the relay did not see the plain traffic');
assert.equal(tls.leaked, 0, 'peer traffic with TLS contained readable content');
assert.ok(tls.bytes > 10000);
assert.ok(plain.held > 0, 'no transfer was held');
console.log(`Peer TLS passed: ${tls.bytes} recorded bytes without the secret, documents or mapping, state transfer adopted, ` +
  `${tls.strangers} members without a valid certificate got nothing, a transfer held for 6 seconds arrived after ${plain.terms} elections`);
