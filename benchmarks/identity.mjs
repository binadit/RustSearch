// Start a disposable loopback server that accepts tokens of an external
// identity provider. The keys and tokens are created here; no provider is
// contacted. Checks grants, refusals, the audit trail and PIT ownership.
import assert from 'node:assert/strict';
import {spawn, spawnSync} from 'node:child_process';
import {createPrivateKey, generateKeyPairSync, sign} from 'node:crypto';
import {chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32',
  'Usage: node benchmarks/identity.mjs BINARY (Unix only)');
const bin = resolve(binary);
const root = mkdtempSync(join(tmpdir(), 'rustsearch-identity-'));
let child;
process.on('exit', () => {
  child?.kill('SIGKILL');
  rmSync(root, {recursive: true, force: true});
});
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.once(signal, () => process.exit(1));

const issuer = 'https://login.example.test/tenant';
const ec = generateKeyPairSync('ec', {namedCurve: 'P-256'});
const rsa = generateKeyPairSync('rsa', {modulusLength: 2048});
const foreign = generateKeyPairSync('ec', {namedCurve: 'P-256'});
const jwk = (pair, kid, alg) => ({...pair.publicKey.export({format: 'jwk'}), kid, alg, use: 'sig'});
const provider = {
  issuer, audience: 'rustsearch', claim: 'groups',
  keys: [jwk(ec, 'ec-1', 'ES256'), jwk(rsa, 'rsa-1', 'RS256')],
  roles: {'ticket-readers': 'read:tickets', 'ticket-writers': 'read:tickets write:tickets', operators: 'admin',
    'own-tickets': 'filter:tickets:owner:${email}', 'ticket-view': 'view:tickets fields:n', 'own-changes': 'edit:tickets:owner:${email} fields:n'}
};
const file = join(root, 'identity.json');
writeFileSync(file, JSON.stringify(provider), {mode: 0o600});
chmodSync(file, 0o600);
const trail = join(root, 'audit.log');

const b64 = value => Buffer.from(typeof value === 'string' ? value : JSON.stringify(value)).toString('base64url');
function token(groups, {alg = 'ES256', pair = alg === 'ES256' ? ec : rsa, kid = alg === 'ES256' ? 'ec-1' : 'rsa-1', claims = {}} = {}) {
  const now = Math.floor(Date.now() / 1000);
  const body = {iss: issuer, aud: 'rustsearch', sub: 'user-1', iat: now, exp: now + 300, groups, ...claims};
  const input = b64({alg, kid, typ: 'JWT'}) + '.' + b64(body);
  const key = createPrivateKey(pair.privateKey.export({format: 'pem', type: 'pkcs8'}));
  const signature = sign('sha256', Buffer.from(input), alg === 'ES256' ? {key, dsaEncoding: 'ieee-p1363'} : key);
  return input + '.' + signature.toString('base64url');
}

// Refusals before a listener exists.
const open = join(root, 'open.json');
writeFileSync(open, JSON.stringify(provider), {mode: 0o644});
chmodSync(open, 0o644);
const broken = join(root, 'broken.json');
writeFileSync(broken, JSON.stringify({...provider, roles: {x: 'filter:tickets:${email}:b'}}), {mode: 0o600});
chmodSync(broken, 0o600);
for (const args of [['--identity-file', open], ['--identity-file', broken], ['--identity-file', join(root, 'absent.json')]]) {
  const result = spawnSync(bin, ['--data', join(root, 'refused'), '--bind', '127.0.0.1:0', ...args], {encoding: 'utf8', timeout: 10000});
  assert.notEqual(result.status, 0, args.join(' '));
  assert.doesNotMatch(result.stdout, /listening/);
}
assert.notEqual(spawnSync(bin, ['--route', join(root, 'route.json'), '--identity-file', file], {timeout: 10000}).status, 0);

child = spawn(bin, ['--data', join(root, 'data'), '--bind', '127.0.0.1:0', '--identity-file', file, '--audit-file', trail],
  {stdio: ['ignore', 'pipe', 'ignore']});
const line = await new Promise((done, fail) => {
  createInterface({input: child.stdout}).once('line', done);
  child.once('exit', () => fail(new Error('server exited')));
});
const port = Number(line.match(/^RustSearch listening on http:\/\/127\.0\.0\.1:(\d+)$/)[1]);

async function call(credential, method, path, body) {
  const response = await fetch(`http://127.0.0.1:${port}${path}`, {
    method, redirect: 'error', signal: AbortSignal.timeout(15000),
    headers: {'content-type': 'application/json', ...(credential ? {authorization: 'Bearer ' + credential} : {})},
    body: body === undefined ? undefined : JSON.stringify(body)
  });
  const text = await response.text();
  return {status: response.status, data: text ? JSON.parse(text) : null};
}

const admin = token(['operators']);
const writer = token(['ticket-writers'], {alg: 'RS256'});
const reader = token(['ticket-readers'], {alg: 'RS256'});
assert.equal((await call(admin, 'PUT', '/tickets', {mappings: {properties: {subject: {type: 'text'}, n: {type: 'long'}, owner: {type: 'keyword'}}}})).status, 200);
assert.equal((await call(writer, 'PUT', '/tickets/_doc/1?refresh=true', {subject: 'printer offline', n: 1, owner: 'ann@example.test'})).status, 201);
assert.equal((await call(writer, 'PUT', '/tickets/_doc/2?refresh=true', {subject: 'printer ready', n: 2, owner: 'bob@example.test'})).status, 201);
const found = await call(reader, 'POST', '/tickets/_search', {query: {match: {subject: 'printer'}}});
assert.equal(found.status, 200);
assert.equal(found.data.hits.total.value, 2);
assert.equal((await call(reader, 'PUT', '/tickets/_doc/3', {subject: 'x'})).status, 403);
assert.equal((await call(reader, 'GET', '/_cat/indices?format=json')).status, 403);
assert.equal((await call(token(['unknown-group']), 'POST', '/tickets/_search', {})).status, 403);
// One role gives every person only the documents that carry their own claim.
for (const [person, id] of [['ann', '1'], ['bob', '2']]) {
  const own = token(['own-tickets'], {claims: {email: person + '@example.test'}});
  const mine = await call(own, 'POST', '/tickets/_search', {query: {bool: {should: [{match_all: {}}, {term: {owner: 'bob@example.test'}}]}}});
  assert.deepEqual([mine.status, mine.data.hits.hits.map(hit => hit._id)], [200, [id]]);
  assert.equal((await call(own, 'POST', '/tickets/_count', {query: {match: {subject: 'printer'}}})).data.count, 1);
  assert.deepEqual([(await call(own, 'GET', '/tickets/_doc/' + id)).data._source.owner, (await call(own, 'GET', '/tickets/_doc/' + (3 - id))).status],
    [person + '@example.test', 404]);
  // The same claim limits which documents this person may change.
  const changer = token(['own-changes'], {claims: {email: person + '@example.test'}});
  for (const [target, doc, expected] of [[id, {n: Number(id)}, 200], [3 - id, {n: 9}, 404], [id, {owner: 'x'}, 403]]) {
    assert.equal((await call(changer, 'POST', '/tickets/_update/' + target, {doc})).status, expected);
  }
  // Joined with another group the grant is ambiguous and refused.
  const joined = token(['own-tickets', 'ticket-readers'], {claims: {email: person + '@example.test'}});
  assert.equal((await call(joined, 'POST', '/tickets/_search', {})).status, 403);
}
for (const email of [undefined, '', ['ann@example.test'], 1]) {
  assert.equal((await call(token(['own-tickets'], {claims: {email}}), 'POST', '/tickets/_search', {})).status, 403);
}
const view = await call(token(['ticket-view']), 'POST', '/tickets/_search', {sort: [{n: 'asc'}]});
assert.deepEqual(view.data.hits.hits.map(hit => hit._source), [{n: 1}, {n: 2}]);
const now = Math.floor(Date.now() / 1000);
for (const bad of [
  token(['operators'], {pair: foreign}),
  token(['operators'], {claims: {exp: now - 120}}),
  token(['operators'], {claims: {iss: 'https://login.example.test/other'}}),
  token(['operators'], {claims: {aud: 'another'}}),
  token(['operators'], {alg: 'RS256', kid: 'ec-1'}),
  admin.slice(0, -4) + 'AAAA',
  writer.slice(0, -4) + 'AAAA',
  token(['operators'], {alg: 'RS256', pair: generateKeyPairSync('rsa', {modulusLength: 2048})}),
  '', 'not-a-token'
]) {
  assert.equal((await call(bad, 'POST', '/tickets/_search', {})).status, 401, bad);
}

// A point in time belongs to the subject that opened it.
const opened = await call(admin, 'POST', '/tickets/_search/point_in_time?keep_alive=30s');
assert.equal(opened.status, 200);
const page = credential => call(credential, 'POST', '/_search',
  {pit: {id: opened.data.pit_id}, size: 1, sort: [{n: 'asc'}, {_id: 'asc'}], query: {match_all: {}}});
assert.equal((await page(token(['operators']))).status, 200);
assert.equal((await page(token(['operators'], {claims: {sub: 'user-2'}}))).status, 404);
assert.equal((await call(admin, 'DELETE', '/_search/point_in_time', {pit_id: [opened.data.pit_id]})).status, 200);

// The trail names the matched groups, never the subject or the token.
child.kill('SIGINT');
await new Promise(done => child.once('exit', done));
child = undefined;
const records = readFileSync(trail, 'utf8').trim().split('\n').map(l => JSON.parse(l.slice(l.indexOf(' ') + 1)));
const callers = new Set(records.map(r => r.caller));
for (const name of ['idp:operators', 'idp:ticket-writers', 'idp:ticket-readers']) assert.ok(callers.has(name), name);
const raw = readFileSync(trail, 'utf8');
assert.doesNotMatch(raw, /user-1|user-2|example\.test/);
assert.ok(!raw.includes(admin.split('.')[2]));
console.log(`ES256 and RS256 grants, a filter per person, a view, 4 startup refusals, 10 invalid tokens, PIT ownership and ${records.length} audit records passed`);
