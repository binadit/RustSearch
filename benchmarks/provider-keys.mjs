// Start one disposable loopback server and a small HTTPS server that stands
// in for an identity provider. It publishes, replaces and withholds signing
// keys. Needs the openssl command. No real provider is contacted.
import assert from 'node:assert/strict';
import {execFileSync, spawn, spawnSync} from 'node:child_process';
import {generateKeyPairSync, randomBytes, sign} from 'node:crypto';
import {chmodSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync} from 'node:fs';
import {createServer} from 'node:https';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32', 'Usage: node benchmarks/provider-keys.mjs BINARY (Unix only)');
const bin = resolve(binary), root = mkdtempSync(join(tmpdir(), 'rustsearch-provider-'));
let child;
process.on('exit', () => { child?.kill('SIGKILL'); rmSync(root, {recursive: true, force: true}); });
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.once(signal, () => process.exit(1));
function put(name, text) {
  const file = join(root, name);
  writeFileSync(file + '.next', text, {mode: 0o600});
  chmodSync(file + '.next', 0o600);
  renameSync(file + '.next', file);
  return file;
}

// An authority and a certificate it issued to the provider.
const at = name => join(root, name), quiet = {stdio: 'ignore'}, curve = ['-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:P-256', '-nodes'];
for (const name of ['ca', 'stranger']) execFileSync('openssl', ['req', '-x509', ...curve, '-days', '1', '-subj', '/CN=' + name, '-keyout', at(name + '.key'), '-out', at(name + '.crt')], quiet);
execFileSync('openssl', ['req', ...curve, '-subj', '/CN=provider', '-keyout', at('leaf.key'), '-out', at('leaf.csr')], quiet);
writeFileSync(at('leaf.ext'), 'subjectAltName=DNS:localhost\n');
execFileSync('openssl', ['x509', '-req', '-in', at('leaf.csr'), '-CA', at('ca.crt'), '-CAkey', at('ca.key'), '-CAcreateserial', '-days', '1', '-extfile', at('leaf.ext'), '-out', at('leaf.crt')], quiet);

const signer = kid => ({kid, ...generateKeyPairSync('ec', {namedCurve: 'P-256'})});
const jwk = key => ({...key.publicKey.export({format: 'jwk'}), kid: key.kid, alg: 'ES256', use: 'sig'});
const [first, second, third] = ['first', 'second', 'third'].map(signer);
const issuer = 'https://login.example.test';
function token(key, group = 'staff') {
  const part = value => Buffer.from(JSON.stringify(value)).toString('base64url');
  const text = part({alg: 'ES256', kid: key.kid}) + '.' + part({iss: issuer, aud: 'rustsearch', sub: 'p1', groups: [group], exp: Math.floor(Date.now() / 1000) + 600});
  return text + '.' + sign('sha256', Buffer.from(text), {key: key.privateKey, dsaEncoding: 'ieee-p1363'}).toString('base64url');
}

// Keys for encryption and unknown types stand next to the signing keys.
const noise = [{...jwk(signer('enc')), use: 'enc', alg: 'ECDH-ES'}, {kty: 'OKP', crv: 'Ed25519', kid: 'ed', x: 'AA'}];
const set = (...keys) => JSON.stringify({keys: [...noise, ...keys.map(jwk)]});
let answer = {status: 503, body: 'busy'};
const asked = [];
const provider = createServer({key: readFileSync(at('leaf.key')), cert: readFileSync(at('leaf.crt'))}, (request, response) => {
  asked.push({method: request.method, url: request.url, headers: request.headers});
  if (answer.silent) return;
  response.writeHead(answer.status, {'content-type': 'application/json', ...answer.headers});
  // Two writes without a length become chunks.
  response.write(answer.body.slice(0, 40));
  response.end(answer.body.slice(40));
});
await new Promise(done => provider.listen(0, '127.0.0.1', done));
const url = `https://localhost:${provider.address().port}/keys?v=1`;
const file = {issuer, audience: 'rustsearch', keys_url: url, keys_ca: at('ca.crt'), roles: {staff: 'read:items', operators: 'admin'}};

let refusals = 0;
for (const change of [{keys: [jwk(first)]}, {keys_url: url.replace('https', 'http')}, {keys_url: url.replace('localhost', 'user@localhost')}, {keys_url: 'https://localhost'},
  {keys_ca: undefined}, {keys_ca: 'ca.crt'}, {keys_refresh_seconds: 43201}, {keys_refresh_seconds: '60'}, {keys_url: undefined}]) {
  const result = spawnSync(bin, ['--data', at('refused'), '--bind', '127.0.0.1:0', '--identity-file', put('bad.json', JSON.stringify({...file, ...change}))], {encoding: 'utf8', timeout: 10000});
  assert.notEqual(result.status, 0, JSON.stringify(change));
  assert.doesNotMatch(result.stdout, /listening/);
  refusals++;
}
assert.equal(asked.length, 0);

const local = randomBytes(32).toString('hex'), later = randomBytes(32).toString('hex');
put('tokens', `${local} admin name:local\n`);
put('identity.json', JSON.stringify(file));
child = spawn(bin, ['--data', at('data'), '--bind', '127.0.0.1:0', '--auth-file', at('tokens'), '--identity-file', at('identity.json'), '--audit-file', at('audit.log')], {stdio: ['ignore', 'pipe', 'pipe']});
const messages = [];
createInterface({input: child.stderr}).on('line', line => messages.push(line));
const ready = await new Promise((done, fail) => {
  createInterface({input: child.stdout}).once('line', done);
  child.once('exit', () => fail(new Error('server exited')));
});
const base = /http:\/\/127\.0\.0\.1:\d+$/.exec(ready)[0];
async function status(credential, method = 'POST', path = '/items/_count', body = {query: {match_all: {}}}) {
  const response = await fetch(base + path, {method, redirect: 'error', signal: AbortSignal.timeout(15000),
    headers: {authorization: 'Bearer ' + credential, 'content-type': 'application/json'}, body: JSON.stringify(body)});
  await response.arrayBuffer();
  return response.status;
}
async function hangup(pattern) {
  const seen = messages.length;
  child.kill('SIGHUP');
  for (let round = 0; round < 300; round++) {
    if (messages.slice(seen).some(line => pattern.test(line))) return;
    await delay(50);
  }
  assert.fail(`no ${pattern} in ${messages.slice(seen)}`);
}

// The provider is down at the start: local tokens work, its own do not yet.
assert.match(messages.join(), /could not renew the provider keys/);
assert.equal(await status(local, 'PUT', '/items', {mappings: {properties: {n: {type: 'long'}}}}), 200);
assert.equal(await status(token(first)), 401);
answer = {status: 200, body: set(first)};
await hangup(/new set of provider keys/);
assert.equal(await status(token(first)), 200);
assert.equal(await status(token(first, 'other')), 403);
assert.equal(await status(token(signer('enc'))), 401);

// An answer that cannot be used changes nothing.
const failures = /could not renew the provider keys/;
const twin = {...signer('x'), kid: 'first'};
for (const bad of [{status: 500, body: set(second)}, {status: 302, headers: {location: url}, body: ''}, {status: 200, body: set()}, {status: 200, body: 'no JSON at all'},
  {status: 200, body: set(first, twin)}, {status: 200, body: set(second), headers: {'content-length': 4000}}, {status: 200, body: set(second) + ' '.repeat(300000)}]) {
  answer = bad;
  await hangup(failures);
  assert.equal(await status(token(first)), 200);
  assert.equal(await status(token(second)), 401);
}
// Neither does a server that the authority does not vouch for.
answer = {status: 200, body: set(second)};
renameSync(at('ca.crt'), at('kept.crt'));
writeFileSync(at('ca.crt'), readFileSync(at('stranger.crt')));
const before = asked.length;
await hangup(failures);
assert.equal(asked.length, before);
assert.equal(await status(token(first)), 200);
renameSync(at('kept.crt'), at('ca.crt'));

// A local token is replaced while the provider does not answer.
answer = {status: 503, body: ''};
put('tokens', `${later} admin name:later\n`);
await hangup(failures);
assert.deepEqual([await status(local), await status(later), await status(token(first))], [401, 200, 200]);

// Nor while it accepts the connection and then stays silent. A shorter
// interval at the same address keeps the keys.
answer = {silent: true};
put('identity.json', JSON.stringify({...file, keys_refresh_seconds: 600}));
for (const [credential, other] of [[local, later], [later, local]]) {
  put('tokens', `${credential} admin name:again\n`);
  const seen = messages.length, begin = Date.now();
  child.kill('SIGHUP');
  while (!messages.slice(seen).some(line => /reloaded its grants/.test(line))) await delay(20);
  assert.ok(Date.now() - begin < 5000, 'the reload waited for the provider');
  assert.deepEqual([await status(credential), await status(other), await status(token(first))], [200, 401, 200]);
  const known = asked.length;
  for (let round = 0; asked.length === known && round < 100; round++) await delay(20);
}

// A token with a new key makes the server look, but not for every token.
answer = {status: 200, body: set(second, third)};
const quietly = asked.length, begin = Date.now();
while (await status(token(second)) === 401) {
  assert.ok(Date.now() - begin < 40000, 'the new key was not found');
  await Promise.all(Array.from({length: 20}, () => status(token(signer('unknown')))));
  await delay(100);
}
assert.ok(asked.length - quietly <= 3, `${asked.length - quietly} requests`);
// The provider withdrew the first key, so its tokens end here too.
assert.deepEqual([await status(token(first)), await status(token(third))], [401, 200]);
for (const {method, url: path, headers} of asked) {
  assert.deepEqual([method, path], ['GET', '/keys?v=1']);
  assert.deepEqual(Object.keys(headers).sort(), ['accept', 'connection', 'host']);
}

child.kill('SIGINT');
await new Promise(done => child.once('exit', done));
child = undefined;
provider.closeAllConnections();
provider.close();
const trail = spawnSync(bin, ['--verify-audit', at('audit.log')], {encoding: 'utf8'});
assert.equal(trail.status, 0, trail.stderr);
const events = readFileSync(at('audit.log'), 'utf8').trim().split('\n').map(line => JSON.parse(line.slice(line.indexOf(' ') + 1)).event);
assert.equal(events.filter(event => event === 'keys').length, 2);
console.log(`${refusals} refused files, a late start, 8 unusable answers, a rotation on demand and ${asked.length} requests to the provider passed`);
