// Start disposable loopback servers with fresh self-signed certificates and
// tokens, and check HTTPS, refusals at startup and browser origins.
// Needs the openssl command. No existing server or data directory is used.
import assert from 'node:assert/strict';
import {execFileSync, spawn, spawnSync} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {request} from 'node:https';
import {connect, createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32',
  'Usage: node benchmarks/tls.mjs BINARY (Unix only)');
const bin = resolve(binary);
const root = mkdtempSync(join(tmpdir(), 'rustsearch-tls-'));
const children = new Set();
process.on('exit', () => {
  for (const child of children) child.kill('SIGKILL');
  rmSync(root, {recursive: true, force: true});
});
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.once(signal, () => process.exit(1));

function certificate(name) {
  const key = join(root, name + '.key'), cert = join(root, name + '.crt');
  execFileSync('openssl', ['req', '-x509', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:P-256',
    '-nodes', '-days', '1', '-subj', '/CN=localhost', '-addext',
    'subjectAltName=IP:127.0.0.1,DNS:localhost', '-keyout', key, '-out', cert], {stdio: 'ignore'});
  chmodSync(key, 0o600);
  return {key, cert};
}
const main = certificate('main');
const other = certificate('other');
// A router accepts only a certificate that an authority issued to a member.
function issued(name) {
  const key = join(root, name + '.key'), cert = join(root, name + '.crt'), wish = join(root, name + '.csr'), extra = join(root, name + '.ext');
  const quiet = {stdio: 'ignore'};
  execFileSync('openssl', ['req', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:P-256', '-nodes', '-subj', '/CN=member',
    '-keyout', key, '-out', wish], quiet);
  writeFileSync(extra, 'subjectAltName=IP:127.0.0.1,DNS:localhost\n');
  execFileSync('openssl', ['x509', '-req', '-in', wish, '-CA', main.cert, '-CAkey', main.key, '-CAcreateserial', '-days', '1',
    '-extfile', extra, '-out', cert], quiet);
  chmodSync(key, 0o600);
  return {key, cert};
}
const leaf = issued('leaf');
const token = randomBytes(32).toString('hex');
const grants = join(root, 'tokens');
writeFileSync(grants, `${token} admin\n`, {mode: 0o600});
chmodSync(grants, 0o600);

// Refusals before a listener exists.
const refused = [
  ['--tls-cert', main.cert],
  ['--tls-key', main.key],
  ['--tls-cert', main.cert, '--tls-key', other.key],
  ['--tls-cert', main.key, '--tls-key', main.key],
  ['--tls-cert', join(root, 'absent.crt'), '--tls-key', main.key],
  ['--tls-cert', main.cert, '--tls-key', main.key, '--failover', '--auth-file', grants, '--bind', '127.0.0.1:19999'],
];
for (const args of refused) {
  const result = spawnSync(bin, ['--data', join(root, 'refused'), '--bind', '127.0.0.1:0', ...args],
    {encoding: 'utf8', timeout: 10000});
  assert.notEqual(result.status, 0, args.join(' '));
  assert.doesNotMatch(result.stdout, /listening/);
}
// Route files with an authority that cannot vouch for anybody.
const badRoutes = ['tls-ca absent.crt', 'tls-ca main.key', 'tls-ca main.crt\ntls-ca main.crt', 'tls-ca'];
for (const line of badRoutes) {
  const file = join(root, 'bad-route.txt');
  writeFileSync(file, `${line}\nshard 0 127.0.0.1:19998\n`);
  const routed = spawnSync(bin, ['--route', file, '--bind', '127.0.0.1:0'], {encoding: 'utf8', timeout: 10000});
  assert.notEqual(routed.status, 0, line);
  assert.doesNotMatch(routed.stdout, /listening/);
}

async function start(args, own = ['--data', join(root, 'data'), '--bind', '127.0.0.1:0']) {
  const child = spawn(bin, [...own, ...args],
    {stdio: ['ignore', 'pipe', 'ignore']});
  children.add(child);
  const line = await new Promise((done, fail) => {
    createInterface({input: child.stdout}).once('line', done);
    child.once('exit', () => fail(new Error('server exited')));
  });
  const match = line.match(/^RustSearch (?:router )?listening on (https?):\/\/127\.0\.0\.1:(\d+)$/);
  assert.ok(match, line);
  return {child, scheme: match[1], port: Number(match[2])};
}

function send(port, method, path, {ca = main.cert, body, headers = {}, timeout = 10000} = {}) {
  return new Promise((done, fail) => {
    const req = request({host: '127.0.0.1', port, method, path, ca: readFileSync(ca),
      headers: {authorization: 'Bearer ' + token, 'content-type': 'application/json', ...headers},
      timeout}, res => {
      let text = '';
      res.setEncoding('utf8');
      res.on('data', chunk => { text += chunk; });
      res.on('end', () => done({status: res.statusCode, text}));
    });
    req.on('error', fail);
    req.on('timeout', () => req.destroy(new Error('timeout')));
    req.end(body === undefined ? undefined : JSON.stringify(body));
  });
}

const server = await start(['--auth-file', grants, '--tls-cert', main.cert, '--tls-key', main.key]);
assert.equal(server.scheme, 'https');
const {port} = server;
assert.equal(JSON.parse((await send(port, 'GET', '/')).text).version.number.length > 0, true);
assert.equal((await send(port, 'GET', '/', {headers: {authorization: ''}})).status, 401);
assert.equal((await send(port, 'PUT', '/notes', {body: {mappings: {properties: {text: {type: 'text'}}}}})).status, 200);
assert.equal((await send(port, 'PUT', '/notes/_doc/1?refresh=true', {body: {text: 'secure transport'}})).status, 201);
const found = JSON.parse((await send(port, 'POST', '/notes/_search', {body: {query: {match: {text: 'transport'}}}})).text);
assert.equal(found.hits.total.value, 1);

// The dashboard origin carries the https scheme; the http origin is foreign.
const host = '127.0.0.1:' + port;
const search = {body: {query: {match_all: {}}}};
assert.equal((await send(port, 'POST', '/notes/_search', {...search, headers: {origin: 'https://' + host}})).status, 200);
assert.equal((await send(port, 'POST', '/notes/_search', {...search, headers: {origin: 'http://' + host}})).status, 403);

// An untrusted certificate fails, and plain HTTP gets no HTTP answer.
await assert.rejects(send(port, 'GET', '/', {ca: other.cert}));
const plain = await new Promise(done => {
  const socket = connect(port, '127.0.0.1', () => socket.write('GET / HTTP/1.1\r\nHost: ' + host + '\r\n\r\n'));
  let text = '';
  socket.setTimeout(5000, () => socket.destroy());
  socket.on('data', chunk => { text += chunk.toString('latin1'); });
  socket.on('close', () => done(text));
  socket.on('error', () => done(text));
});
assert.doesNotMatch(plain, /^HTTP\/1\.1 200/);
assert.equal((await send(port, 'GET', '/notes/_count')).status, 200);

// A restart over the same data serves the stored document over HTTPS again.
server.child.kill('SIGINT');
await new Promise(done => server.child.once('exit', done));
const again = await start(['--auth-file', grants, '--tls-cert', main.cert, '--tls-key', main.key]);
assert.equal(JSON.parse((await send(again.port, 'POST', '/notes/_count', {body: {}})).text).count, 1);

// Two shards of one member each and their router, all over HTTPS.
async function freePort() {
  const probe = createServer();
  await new Promise(done => probe.listen(0, '127.0.0.1', done));
  const {port: free} = probe.address();
  await new Promise(done => probe.close(done));
  return free;
}
const members = [];
for (const shard of [0, 1]) {
  const http = await freePort(), file = join(root, `member-${shard}.json`);
  writeFileSync(file, JSON.stringify({group: randomBytes(16).toString('hex'), id: 1, secret: randomBytes(32).toString('hex'),
    members: [{id: 1, peer: `127.0.0.1:${await freePort()}`, http: `127.0.0.1:${http}`}]}), {mode: 0o600});
  chmodSync(file, 0o600);
  const child = await start(['--cluster', file, '--auth-file', grants, '--tls-cert', leaf.cert, '--tls-key', leaf.key],
    ['--data', join(root, `shard-${shard}`), '--bind', `127.0.0.1:${http}`]);
  assert.equal(child.scheme, 'https');
  members.push(http);
}
for (const http of members) {
  for (let tries = 0; ; tries++) {
    const state = JSON.parse((await send(http, 'GET', '/_rustsearch/replication')).text);
    if (state.role === 'leader') {
      assert.equal(state.leader, `https://127.0.0.1:${http}`);
      assert.equal(state.members[0].http, `https://127.0.0.1:${http}`);
      break;
    }
    assert.ok(tries < 300, 'no leader');
    await new Promise(done => setTimeout(done, 100));
  }
}
async function router(lines, args = ['--tls-cert', main.cert, '--tls-key', main.key]) {
  const file = join(root, `route-${randomBytes(4).toString('hex')}.txt`);
  writeFileSync(file, lines.join('\n') + '\n');
  return start(args, ['--route', file, '--bind', '127.0.0.1:0']);
}
const shards = members.map((http, shard) => `shard ${shard} 127.0.0.1:${http}`);
const front = await router(['tls-ca main.crt', ...shards]);
assert.equal(front.scheme, 'https');
assert.equal((await send(front.port, 'PUT', '/spread', {body: {mappings: {properties: {n: {type: 'long'}}}}})).status, 200);
for (let n = 0; n < 24; n++) assert.equal((await send(front.port, 'PUT', `/spread/_doc/id-${n}`, {body: {n}})).status, 201);
const counts = [];
for (const http of members) counts.push(JSON.parse((await send(http, 'POST', '/spread/_count', {body: {}})).text).count);
assert.ok(counts.every(count => count > 0) && counts[0] + counts[1] === 24, counts.join());
assert.equal(JSON.parse((await send(front.port, 'POST', '/spread/_count', {body: {}})).text).count, 24);
assert.equal((await send(front.port, 'POST', '/spread/_count', {body: {}, headers: {authorization: 'Bearer wrong'}})).status, 401);

// A router that trusts another authority sends neither the token nor the write.
const heard = [];
const impostor = createServer(socket => {
  socket.on('data', data => { heard.push(data); socket.end(); });
  socket.on('error', () => {});
});
await new Promise(done => impostor.listen(0, '127.0.0.1', done));
const strict = await Promise.all([
  router(['tls-ca other.crt', ...shards]),
  router(['tls-ca main.crt', shards[0], `shard 1 127.0.0.1:${impostor.address().port}`]),
]);
await Promise.all(strict.map(async ({port: to}) => {
  const reply = await send(to, 'PUT', '/spread', {body: {}, timeout: 30000});
  assert.equal(reply.status, 503, reply.text);
  assert.equal(JSON.parse(reply.text).error.type, 'shard_unavailable');
}));
const spoken = Buffer.concat(heard);
assert.ok(spoken.length > 0 && !spoken.includes(token) && !spoken.includes('HTTP/1.1'), 'the token left without a trusted certificate');
impostor.close();
console.log(`HTTPS, ${refused.length + badRoutes.length} startup refusals, origins, untrusted certificate, plain HTTP and restart passed, ` +
  'also through a router to two shards, which sent nothing to members it does not trust');
again.child.kill('SIGINT');
await new Promise(done => again.child.once('exit', done));
process.exit(0);
