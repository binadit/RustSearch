// Start disposable loopback servers with fresh self-signed certificates and
// tokens, and check HTTPS, refusals at startup and browser origins.
// Needs the openssl command. No existing server or data directory is used.
import assert from 'node:assert/strict';
import {execFileSync, spawn, spawnSync} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {request} from 'node:https';
import {connect} from 'node:net';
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
  ['--tls-cert', main.cert, '--tls-key', main.key, '--cluster', join(root, 'cluster.json'), '--bind', '127.0.0.1:19999'],
];
for (const args of refused) {
  const result = spawnSync(bin, ['--data', join(root, 'refused'), '--bind', '127.0.0.1:0', ...args],
    {encoding: 'utf8', timeout: 10000});
  assert.notEqual(result.status, 0, args.join(' '));
  assert.doesNotMatch(result.stdout, /listening/);
}
const routed = spawnSync(bin, ['--route', join(root, 'route.json'), '--tls-cert', main.cert, '--tls-key', main.key],
  {encoding: 'utf8', timeout: 10000});
assert.notEqual(routed.status, 0);

async function start(args) {
  const child = spawn(bin, ['--data', join(root, 'data'), '--bind', '127.0.0.1:0', ...args],
    {stdio: ['ignore', 'pipe', 'ignore']});
  children.add(child);
  const line = await new Promise((done, fail) => {
    createInterface({input: child.stdout}).once('line', done);
    child.once('exit', () => fail(new Error('server exited')));
  });
  const match = line.match(/^RustSearch listening on (https?):\/\/127\.0\.0\.1:(\d+)$/);
  assert.ok(match, line);
  return {child, scheme: match[1], port: Number(match[2])};
}

function send(port, method, path, {ca = main.cert, body, headers = {}} = {}) {
  return new Promise((done, fail) => {
    const req = request({host: '127.0.0.1', port, method, path, ca: readFileSync(ca),
      headers: {authorization: 'Bearer ' + token, 'content-type': 'application/json', ...headers},
      timeout: 10000}, res => {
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
console.log(`HTTPS, ${refused.length + 1} startup refusals, origins, untrusted certificate, plain HTTP and restart passed`);
again.child.kill('SIGINT');
await new Promise(done => again.child.once('exit', done));
process.exit(0);
