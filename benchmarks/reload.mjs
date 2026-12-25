// Unix. Start one disposable loopback server, change its grant files while it
// runs and send SIGHUP. No existing server or data directory is used.
import assert from 'node:assert/strict';
import {spawn, spawnSync} from 'node:child_process';
import {generateKeyPairSync, randomBytes, sign} from 'node:crypto';
import {chmodSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32',
  'Usage: node benchmarks/reload.mjs BINARY (Unix only)');
const bin = resolve(binary), root = mkdtempSync(join(tmpdir(), 'rustsearch-reload-'));
let child;
process.on('exit', () => { child?.kill('SIGKILL'); rmSync(root, {recursive: true, force: true}); });
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.once(signal, () => process.exit(1));

const secret = () => randomBytes(32).toString('hex');
const [steady, first, second, reader, late] = Array.from({length: 5}, secret);
const grants = join(root, 'tokens'), identity = join(root, 'identity.json'), trail = join(root, 'audit.log');
function put(file, text, mode = 0o600) {
  writeFileSync(file + '.next', text, {mode: 0o600});
  chmodSync(file + '.next', mode);
  renameSync(file + '.next', file);
}
const signer = kid => ({kid, ...generateKeyPairSync('ec', {namedCurve: 'P-256'})});
const provider = (key, role) => JSON.stringify({issuer: 'https://login.example.org', audience: 'rustsearch',
  keys: [{...key.publicKey.export({format: 'jwk'}), kid: key.kid}], roles: {staff: role}});
function jwt(key) {
  const part = value => Buffer.from(JSON.stringify(value)).toString('base64url');
  const text = part({alg: 'ES256', kid: key.kid}) + '.' + part({iss: 'https://login.example.org', aud: 'rustsearch', sub: 'p1',
    groups: ['staff'], exp: Math.floor(Date.now() / 1000) + 600});
  return text + '.' + sign('sha256', Buffer.from(text), {key: key.privateKey, dsaEncoding: 'ieee-p1363'}).toString('base64url');
}
const [oldKey, newKey] = [signer('old'), signer('new')];
put(grants, `${steady} admin name:steady\n${first} admin name:first\n${reader} read:items name:reader\n`);
put(identity, provider(oldKey, 'read:items'));

child = spawn(bin, ['--data', join(root, 'data'), '--bind', '127.0.0.1:0', '--auth-file', grants, '--identity-file', identity, '--audit-file', trail],
  {stdio: ['ignore', 'pipe', 'pipe']});
const messages = [];
createInterface({input: child.stderr}).on('line', line => messages.push(line));
const ready = await new Promise((done, fail) => {
  createInterface({input: child.stdout}).once('line', done);
  child.once('exit', () => fail(new Error('server exited')));
});
const base = /http:\/\/127\.0\.0\.1:\d+$/.exec(ready)[0];
async function send(token, method, path, body) {
  const response = await fetch(base + path, {method, redirect: 'error', signal: AbortSignal.timeout(30000),
    headers: {authorization: 'Bearer ' + token, 'content-type': 'application/json'}, body: body && JSON.stringify(body)});
  const text = await response.text();
  if (response.status === 400) console.error(method, path.replace(/pit_id.*/, ''), text);
  return {status: response.status, body: text ? JSON.parse(text) : null};
}
const status = async (token, method, path, body) => (await send(token, method, path, body)).status;
async function reload(expected) {
  const seen = messages.length;
  child.kill('SIGHUP');
  for (let tries = 0; messages.length === seen; tries++) {
    assert.ok(tries < 600, 'no answer to SIGHUP');
    await delay(50);
  }
  assert.match(messages.at(-1), expected);
}
const done = /^RustSearch reloaded its grants$/, kept = /^RustSearch kept its old grants: /;

assert.equal(await status(steady, 'PUT', '/items', {mappings: {properties: {n: {type: 'long'}}}}), 200);
assert.equal(await status(steady, 'PUT', '/other', {mappings: {properties: {n: {type: 'long'}}}}), 200);
for (let n = 0; n < 4; n++) assert.equal(await status(steady, 'PUT', `/items/_doc/${n}?refresh=true`, {n}), 201);
const page = id => ({size: 2, query: {match_all: {}}, sort: [{n: 'asc'}, {_id: 'asc'}], pit: {id}});
const open = async token => (await send(token, 'POST', '/items/_search/point_in_time?keep_alive=60s')).body.pit_id;
const [mine, theirs] = [await open(steady), await open(first)];
assert.equal(await status(first, 'POST', '/_search', page(theirs)), 200);
const used = performance.now();
assert.equal(await status(jwt(oldKey), 'GET', '/items/_count'), 200);

// One caller keeps working through every change below.
let running = true, served = 0;
const traffic = (async () => {
  while (running) { assert.equal(await status(steady, 'POST', '/items/_count', {}), 200); served++; }
})();

// Another admin token takes the line of the removed one, and the lines move.
put(grants, `${reader} read:other name:reader\n${second} admin name:second\n${steady} admin name:steady\n${late} read:other name:late\n`);
assert.equal(await status(second, 'GET', '/items'), 401, 'a file change alone grants nothing');
await reload(done);
assert.equal(await status(first, 'GET', '/items'), 401, 'a removed token still works');
assert.equal(await status(second, 'GET', '/items'), 200);
assert.equal(await status(second, 'POST', '/_search', page(theirs)), 404, 'a new token continued a session of the removed one');
assert.equal(await status(steady, 'POST', '/_search', page(mine)), 200, 'a kept token lost its session');
assert.deepEqual([await status(reader, 'GET', '/items/_count'), await status(reader, 'GET', '/other/_count')], [403, 200]);
assert.equal(await status(late, 'GET', '/other/_count'), 200);

assert.ok(performance.now() - used < 60000, 'the session expired before it was tested');

// A token that returns is a new one.
put(grants, `${first} admin name:first\n${steady} admin name:steady\n${reader} read:items name:reader\n`);
await reload(done);
assert.equal(await status(first, 'POST', '/_search', page(theirs)), 404, 'a returned token continued its old session');

// The provider rotates its key.
put(identity, provider(newKey, 'read:other'));
await reload(done);
assert.deepEqual([await status(jwt(oldKey), 'GET', '/other/_count'), await status(jwt(newKey), 'GET', '/other/_count'),
  await status(jwt(newKey), 'GET', '/items/_count')], [401, 200, 403]);

// A file that would stop a start changes nothing, also when the other is valid.
const good = `${steady} admin name:steady\n`;
for (const [file, text, mode] of [[grants, '', 0o600], [grants, good + good, 0o600], [grants, good, 0o644], [identity, '{}', 0o600]]) {
  const before = readFileSync(file);
  put(file, text, mode);
  if (file === identity) put(grants, good);
  await reload(kept);
  assert.ok(!messages.at(-1).includes(steady), 'a token in a message');
  assert.deepEqual([await status(first, 'GET', '/items'), await status(reader, 'GET', '/items/_count'), await status(jwt(newKey), 'GET', '/other/_count')], [200, 200, 200]);
  put(file, before);
}
await reload(done);
assert.equal(await status(first, 'GET', '/items'), 401);

running = false;
await traffic;
assert.ok(served > 10);
child.kill('SIGINT');
assert.equal(await new Promise(over => child.once('exit', over)), 0);
const records = readFileSync(trail, 'utf8').trim().split('\n').map(line => JSON.parse(line.slice(line.indexOf('{'))));
assert.deepEqual(records.filter(record => record.event === 'reload').map(record => record.status), [200, 200, 200, 400, 400, 400, 400, 200]);
assert.equal(spawnSync(bin, ['--verify-audit', trail]).status, 0);
console.log(`Grants reloaded: 4 changes and 4 refused files, revoked and moved tokens, sessions, a rotated provider key, ${served} uninterrupted requests and 8 audit records passed`);
