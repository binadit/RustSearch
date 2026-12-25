// Unix. Copy an index from two shards to three with tools/reshard.mjs, kill
// the tool halfway, continue it, and check that it reports every kind of
// difference. Starts only its own processes on fresh loopback data.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {chmodSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {shardOf} from '../tools/reshard.mjs';

// With --reborn it also waits until the servers forget a deleted version,
// which takes another two minutes.
const [binary, reborn, ...extra] = process.argv.slice(2);
assert.ok(binary && [undefined, '--reborn'].includes(reborn) && extra.length === 0 && process.platform !== 'win32', 'Usage: node benchmarks/reshard.mjs BINARY [--reborn] (Unix only)');
const root = mkdtempSync(join(tmpdir(), 'rustsearch-reshard-'));
const children = new Set();
process.on('exit', () => {
  for (const child of children) child.kill('SIGKILL');
  rmSync(root, {recursive: true, force: true});
});
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.once(signal, () => process.exit(1));
// Only stops a run that hangs. A busy machine needs several minutes.
setTimeout(() => { console.error('overall deadline exceeded'); process.exit(1); }, 900000).unref();

// Computed with a separate implementation, see server/src/shards.rs.
for (const [id, three, five] of [['item-0', 0, 4], ['item-1', 0, 3], ['item-5', 1, 4], ['item-10', 2, 2], ['caf\u00e9', 1, 2], ['\u{1f600}', 0, 3]]) {
  assert.deepEqual([shardOf(id, 3), shardOf(id, 5)], [three, five], id);
}

async function freePort() {
  const server = createServer();
  const port = await new Promise(done => server.listen(0, '127.0.0.1', () => done(server.address().port)));
  await new Promise(done => server.close(done));
  return port;
}
const token = randomBytes(32).toString('hex'), reader = randomBytes(32).toString('hex');
const grants = join(root, 'tokens');
writeFileSync(grants, `${token} admin\n${reader} read:items\n`, {mode: 0o600});
chmodSync(grants, 0o600);
async function launch(args) {
  const child = spawn(resolve(binary), args, {stdio: ['ignore', 'pipe', 'inherit']});
  children.add(child);
  child.once('close', () => children.delete(child));
  const bind = args[args.indexOf('--bind') + 1];
  running.set(Number(bind.split(':')[1]), child);
  await new Promise((done, fail) => {
    child.stdout.once('data', done);
    child.once('close', () => fail(new Error('process did not start')));
  });
}
async function call(port, method, path, body) {
  const response = await fetch(`http://127.0.0.1:${port}${path}`, {method, body: typeof body === 'string' ? body : JSON.stringify(body),
    headers: {authorization: `Bearer ${token}`, 'content-type': typeof body === 'string' ? 'application/x-ndjson' : 'application/json'}});
  const text = await response.text();
  return {status: response.status, text, body: text ? JSON.parse(text) : null};
}
let sets = 0;
// Groups of one member. The shard probe covers loss of members.
const running = new Map();
async function cluster(shards) {
  const set = sets++, members = [];
  for (let shard = 0; shard < shards; shard++) {
    const http = await freePort(), peer = await freePort(), file = join(root, `member-${set}-${shard}.json`);
    writeFileSync(file, JSON.stringify({group: randomBytes(16).toString('hex'), id: 1, secret: randomBytes(32).toString('hex'),
      members: [{id: 1, peer: `127.0.0.1:${peer}`, http: `127.0.0.1:${http}`}]}), {mode: 0o600});
    await launch(['--data', join(root, `data-${set}-${shard}`), '--bind', `127.0.0.1:${http}`, '--cluster', file, '--auth-file', grants]);
    members.push(http);
  }
  const route = join(root, `route-${set}.txt`), port = await freePort();
  writeFileSync(route, members.map((http, shard) => `shard ${shard} 127.0.0.1:${http}\n`).join(''));
  await launch(['--route', route, '--bind', `127.0.0.1:${port}`]);
  return {route, port, members};
}
function tool(from, to, {field = 'n', index = 'items', auth = token, port = to.port, killAfter, flags = [], pause} = {}) {
  const child = spawn(process.execPath, [resolve('tools/reshard.mjs'), from.route, to.route, String(port), index, field, ...flags],
    {env: {PATH: process.env.PATH, RUSTSEARCH_TOKEN: auth}, stdio: ['ignore', 'pipe', 'pipe']});
  children.add(child);
  let out = '', err = '';
  child.stdout.on('data', data => { out += data; });
  child.stderr.on('data', data => {
    err += data;
    if (killAfter && err.split('\n').length > killAfter) child.kill('SIGKILL');
    if (pause && err.includes('documents sent')) {
      const change = pause;
      pause = undefined;
      child.kill('SIGSTOP');
      change().catch(error => { console.error(error); process.exit(1); }).then(() => child.kill('SIGCONT'));
    }
  });
  return new Promise(done => child.once('close', (code, signal) => { children.delete(child); done({code, signal, out, err}); }));
}
const refused = (result, reason) => {
  assert.equal(result.code, 1, JSON.stringify(result));
  assert.equal(result.out, '');
  assert.match(result.err, reason);
  assert.doesNotMatch(result.err, /printer|doc-\d/, 'an error quotes a document');
};

const from = await cluster(2), to = await cluster(3);
const mappings = {properties: {n: {type: 'long'}, big: {type: 'long'}, label: {type: 'text'}, code: {type: 'keyword'}, price: {type: 'double'},
  10: {type: 'keyword'}, 2: {type: 'keyword'}, blob: {type: 'text'}}};
assert.equal((await call(from.port, 'PUT', '/items', {mappings})).status, 200);
const TOTAL = 3000;
const ids = Array.from({length: TOTAL}, (_, n) => n % 50 === 0 ? `caf\u00e9 ${n}/\ud83d\ude00` : `doc-${n}`);
for (let at = 0; at < TOTAL; at += 500) {
  // Many equal paging values, some missing, and integers a double cannot hold.
  const lines = ids.slice(at, at + 500).map((id, n) => `${JSON.stringify({index: {_id: id}})}\n{"label":"printer ${at + n}","big":${9007199254740993n + BigInt(at + n)},"10":"x","2":"y","price":1.0${(at + n) % 9 ? `,"n":${(at + n) % 40}` : ''}}\n`);
  const reply = await call(from.port, 'POST', '/items/_bulk', lines.join(''));
  assert.equal(reply.body.errors, false, JSON.stringify(reply.body.items.find(item => item.index.error)));
}
// Large documents force smaller pages: one shard holds more of them than
// one response of 16 MiB may carry.
const large = Array.from({length: 100}, (_, n) => `large-${n}`).filter(id => shardOf(id, 2) === 0).slice(0, 20);
for (const id of large) {
  ids.push(id);
  const reply = await call(from.port, 'PUT', `/items/_doc/${id}`, {n: 7, code: 'x', blob: 'b b b b b '.repeat(90000)});
  assert.equal(reply.status, 201, reply.body?.error?.type);
}
// Higher versions, and deleted documents that must stay away.
for (let n = 1; n < 20; n++) for (let round = 0; round < n % 4; round++) {
  assert.equal((await call(from.port, 'POST', `/items/_update/doc-${n}`, {doc: {code: `r${round}`}})).status, 200);
}
for (const id of ['doc-30', 'doc-31', 'doc-32']) {
  assert.equal((await call(from.port, 'DELETE', `/items/_doc/${id}`)).status, 200);
  ids.splice(ids.indexOf(id), 1);
}
assert.equal((await call(from.port, 'POST', '/items/_refresh')).status, 200);

// Refusals that come before any write.
refused(await tool(from, to, {field: 'code'}), /must be mapped as long/);
refused(await tool(from, to, {index: 'absent'}), /do not have this index/);
refused(await tool(from, to, {auth: reader}), /admin token is required/);
refused(await tool(from, from), /must not use members of the old ones/);
refused(await tool(from, to, {port: from.port}), /does not serve a router for the new route file/);
assert.equal((await call(to.port, 'HEAD', '/items')).status, 404);

// Killed halfway, then continued by the same command.
const killed = await tool(from, to, {killAfter: 4});
assert.equal(killed.signal, 'SIGKILL', JSON.stringify(killed));
await call(to.port, 'POST', '/items/_refresh');
const partial = (await call(to.port, 'POST', '/items/_count', {})).body.count;
assert.ok(partial > 0 && partial < ids.length, `the interrupted copy holds ${partial}`);
const done = await tool(from, to);
assert.equal(done.code, 0, done.err);
const report = JSON.parse(done.out);
assert.equal(report.documents, ids.length);
assert.equal(report.written + report.present, ids.length);
assert.ok(report.present >= partial, JSON.stringify(report));

// Judge the result without the tool: text, version and shard of every ID.
const expected = [0, 1, 2].map(shard => ids.filter(id => shardOf(id, 3) === shard).length);
assert.deepEqual(report.shards, expected);
for (let at = 0; at < ids.length; at += 10) {
  const part = {ids: ids.slice(at, at + 10)};
  const strip = text => text.replace(/"_(seq_no|primary_term)":\d+,?/g, '').replace(/,}/g, '}');
  const [before, after] = [await call(from.port, 'POST', '/items/_mget', part), await call(to.port, 'POST', '/items/_mget', part)];
  assert.equal(before.status, 200);
  assert.equal(strip(after.text), strip(before.text));
}
const one = await call(to.port, 'GET', '/items/_source/doc-1');
assert.match(one.text, /"big":9007199254740994[,}]/);
assert.equal((await call(to.port, 'GET', '/items/_doc/doc-3')).body._version, 4);
assert.equal((await call(to.port, 'GET', '/items/_doc/doc-30')).status, 404);

// The large documents made their point. Without them the rest is quick.
ids.splice(0, ids.length, ...ids.filter(id => !large.includes(id)));
for (const side of [from, to]) {
  const reply = await call(side.port, 'POST', '/items/_bulk', large.map(id => `${JSON.stringify({delete: {_id: id}})}\n`).join(''));
  assert.equal(reply.body.errors, false);
  assert.equal((await call(side.port, 'POST', '/items/_refresh')).status, 200);
}

// Repeating a finished copy writes nothing.
const again = JSON.parse((await tool(from, to)).out);
assert.deepEqual([again.written, again.present, again.documents], [0, ids.length, ids.length]);

// A document that only the new shards have.
assert.equal((await call(to.port, 'PUT', '/items/_doc/extra', {n: 1})).status, 201);
refused(await tool(from, to), /totals differ/);
assert.equal((await call(to.port, 'DELETE', '/items/_doc/extra')).status, 200);
assert.equal((await tool(from, to)).code, 0);
// The same version with another source, and the same source with another
// version. Each must be noticed by itself.
const kept = await call(from.port, 'GET', '/items/_doc/doc-5');
const put = (source, version, type) => call(to.port, 'PUT', `/items/_doc/doc-5?version=${version}&version_type=${type}`, source);
assert.equal((await put({...kept.body._source, code: 'changed'}, kept.body._version, 'external_gte')).status, 200);
refused(await tool(from, to), /differs from its source/);
assert.equal((await call(from.port, 'PUT', '/items/_doc/doc-5', {n: 5})).status, 200);
assert.equal((await put({n: 5}, kept.body._version + 1, 'external')).status, 200);
assert.equal((await tool(from, to)).code, 0);
assert.equal((await put({n: 5}, kept.body._version + 2, 'external')).status, 200);
refused(await tool(from, to), /differs from its source/);

// With --block the tool stops the writers itself. Every write that was
// acknowledged at any moment is then in the copy.
const live = await cluster(3);
let writing = true;
const acknowledged = [], turned = [];
const writers = [0, 1, 2].map(async writer => {
  for (let n = 0; writing; n++) {
    const id = `live-${writer}-${n}`;
    const reply = await call(from.port, 'PUT', `/items/_doc/${id}`, {n});
    if (reply.status === 201) acknowledged.push(id);
    else {
      assert.deepEqual([reply.status, reply.body.error.type], [403, 'cluster_block_exception']);
      turned.push(id);
      await new Promise(done => setTimeout(done, 20));
    }
  }
});
while (acknowledged.length < 3) await new Promise(done => setTimeout(done, 50));
const before = acknowledged.length;
const frozen = await tool(from, live, {flags: ['--block']});
writing = false;
await Promise.all(writers);
assert.equal(frozen.code, 0, frozen.err);
assert.ok(before > 0 && turned.length > 0, `${before} landed, ${turned.length} refused`);
assert.deepEqual([JSON.parse(frozen.out).blocked, JSON.parse(frozen.out).documents], [true, ids.length + acknowledged.length]);
for (let at = 0; at < acknowledged.length; at += 200) {
  const reply = await call(live.port, 'POST', '/items/_mget', {ids: acknowledged.slice(at, at + 200)});
  assert.ok(reply.body.docs.every(doc => doc.found), 'an acknowledged write is missing');
}
// The source stays blocked until somebody decides otherwise.
assert.equal((await call(from.port, 'PUT', '/items/_doc/later', {n: 1})).status, 403);
for (const member of from.members) assert.equal((await call(member, 'PUT', '/items/_settings', {'index.blocks.write': false})).status, 200);

// With --live clients keep writing during the copy. Judge the result against
// the source itself: every document, version and number of documents.
const strip = text => text.replace(/"_(seq_no|primary_term)":\d+,?/g, '').replace(/,}/g, '}');
async function same(side, wanted) {
  for (const one of [from, side]) assert.equal((await call(one.port, 'POST', '/items/_refresh')).status, 200);
  const counts = await Promise.all([from, side].map(async one => (await call(one.port, 'POST', '/items/_count', {})).body.count));
  assert.equal(counts[1], counts[0]);
  for (let at = 0; at < wanted.length; at += 200) {
    const part = {ids: wanted.slice(at, at + 200)};
    const [left, right] = await Promise.all([from, side].map(one => call(one.port, 'POST', '/items/_mget', part)));
    assert.equal(left.status, 200);
    assert.equal(strip(right.text), strip(left.text));
  }
}
const unblock = async () => { for (const member of from.members) assert.equal((await call(member, 'PUT', '/items/_settings', {'index.blocks.write': false})).status, 200); };
const moving = await cluster(3), touched = [...ids];
let busy = true, changes = 0, halted = 0;
const editors = [0, 1, 2].map(async writer => {
  for (let n = 0; busy; n++) {
    // Each writer has its own documents. The sort value moves too.
    const own = ids[(n * 3 + writer) % ids.length], fresh = `moving-${writer}-${n}`;
    const [method, path, body] = [['PUT', `/items/_doc/${fresh}`, {n}], ['POST', `/items/_update/${encodeURIComponent(own)}`, {doc: {n: (n * 7) % 90, code: `m${n}`}}],
      ['DELETE', `/items/_doc/${encodeURIComponent(own)}`], ['PUT', `/items/_doc/${encodeURIComponent(own)}`, {n: n % 50, code: 'back'}]][n % 4];
    if (n % 4 === 0) touched.push(fresh);
    const reply = await call(from.port, method, path, body);
    if (reply.status === 403) { halted++; await new Promise(done => setTimeout(done, 20)); }
    else { assert.ok([200, 201, 404].includes(reply.status), reply.text); changes++; }
  }
});
while (changes < 3) await new Promise(done => setTimeout(done, 50));
const flowing = await tool(from, moving, {flags: ['--live']});
busy = false;
await Promise.all(editors);
assert.equal(flowing.code, 0, flowing.err);
const flow = JSON.parse(flowing.out);
assert.ok(flow.blocked && flow.passes >= 1 && halted > 0 && changes > 10, `${flowing.out} ${changes} changes`);
await same(moving, touched);
await unblock();

// Held still after its first page: what it copied is then changed, deleted
// and, with --reborn, deleted, forgotten and created again.
const still = await cluster(2);
let hit = [];
const paused = await tool(from, still, {flags: ['--live'], pause: async () => {
  await call(still.port, 'POST', '/items/_refresh');
  const found = [];
  for (let at = 0; at < touched.length; at += 200) found.push(...(await call(still.port, 'POST', '/items/_mget', {ids: touched.slice(at, at + 200)})).body.docs.filter(doc => doc.found));
  assert.ok(found.length >= 20, `only ${found.length} copied before the pause`);
  hit = found.slice(0, 20).map(doc => doc._id);
  const path = id => `/items/_doc/${encodeURIComponent(id)}`;
  for (const id of hit.slice(0, 5)) assert.equal((await call(from.port, 'PUT', path(id), {n: 1, code: 'changed'})).status, 200);
  for (const id of hit.slice(5)) assert.equal((await call(from.port, 'DELETE', path(id))).status, 200);
  if (reborn) await new Promise(done => setTimeout(done, 62000));
  for (const id of hit.slice(10)) assert.equal((await call(from.port, 'PUT', path(id), {n: 2, code: 'again'})).status, 201);
  if (reborn) assert.equal((await call(from.port, 'GET', path(hit[10]))).body._version, 1);
}});
assert.equal(paused.code, 0, paused.err);
assert.ok(JSON.parse(paused.out).while_blocked.removed >= 5, paused.out);
await same(still, touched);
for (const id of hit.slice(5, 10)) assert.equal((await call(still.port, 'HEAD', `/items/_doc/${encodeURIComponent(id)}`)).status, 404);
await unblock();

// A repeat recognizes what is there. A document that only the new shards
// have is found before the writers are stopped.
const repeat = await tool(from, still, {flags: ['--live']});
assert.equal(repeat.code, 0, repeat.err);
assert.equal(JSON.parse(repeat.out).written, 0);
await unblock();
// Neither does it replace a document that it did not write in this run.
const odd = `/items/_doc/${encodeURIComponent(hit[0])}`, right = (await call(from.port, 'GET', odd)).body;
const overwrite = source => call(still.port, 'PUT', `${odd}?version=${right._version}&version_type=external_gte`, source);
assert.equal((await overwrite({n: 1, code: 'foreign'})).status, 200);
refused(await tool(from, still, {flags: ['--live']}), /differs from its source/);
assert.equal((await call(still.port, 'GET', odd)).body._source.code, 'foreign');
assert.equal((await overwrite(right._source)).status, 200);
assert.equal((await call(still.port, 'PUT', '/items/_doc/stray', {n: 1})).status, 201);
refused(await tool(from, still, {flags: ['--live']}), /documents that the source lacks/);
assert.equal((await call(still.port, 'HEAD', '/items/_doc/stray')).status, 200, 'it removed a document that it did not write');
assert.equal((await call(from.port, 'PUT', '/items/_doc/open', {n: 1})).status, 201, 'the source was blocked for nothing');
assert.equal((await call(from.port, 'DELETE', '/items/_doc/open')).status, 200);

// An index with another mapping on the new shards, and an old shard that
// holds a document of another shard.
const other = await cluster(1);
assert.equal((await call(other.port, 'PUT', '/items', {mappings: {properties: {n: {type: 'long'}}}})).status, 200);
refused(await tool(from, other), /another mapping/);
const astray = ids.find(id => shardOf(id, 2) === 0);
assert.equal((await call(from.members[1], 'PUT', `/items/_doc/${encodeURIComponent(astray)}`, {n: 1})).status, 201);
const fresh = await cluster(1);
refused(await tool(from, fresh), /document of another shard/);
// A group of three that loses two members for good. Its last member serves
// the copy into a new group only when the operator asks for that.
const http = [], peer = [];
for (let n = 0; n < 3; n++) { http.push(await freePort()); peer.push(await freePort()); }
const start = async n => {
  const file = join(root, `triple-${n}.json`);
  writeFileSync(file, JSON.stringify({group: 'ab'.repeat(16), id: n + 1, secret: 'disposable probe secret, never used again',
    members: http.map((port, at) => ({id: at + 1, peer: `127.0.0.1:${peer[at]}`, http: `127.0.0.1:${port}`}))}), {mode: 0o600});
  await launch(['--data', join(root, `triple-data-${n}`), '--bind', `127.0.0.1:${http[n]}`, '--cluster', file, '--auth-file', grants]);
};
for (let n = 0; n < 3; n++) await start(n);
const triple = {route: join(root, 'triple-route.txt'), port: await freePort()};
writeFileSync(triple.route, `shard 0 ${http.map(port => `127.0.0.1:${port}`).join(' ')}\n`);
await launch(['--route', triple.route, '--bind', `127.0.0.1:${triple.port}`]);
assert.equal((await call(triple.port, 'PUT', '/items', {mappings})).status, 200);
const rows = Array.from({length: 300}, (_, n) => `${JSON.stringify({index: {_id: `row-${n}`}})}\n{"n":${n % 20}}\n`);
assert.equal((await call(triple.port, 'POST', '/items/_bulk', rows.join(''))).body.errors, false);
const state = async n => (await call(http[n], 'GET', '/_rustsearch/replication')).body;
for (;;) {
  const states = await Promise.all([0, 1, 2].map(state));
  if (states.every(one => one.applied === states[0].last && one.last === states[0].last)) break;
  await new Promise(done => setTimeout(done, 50));
}
// Member 3 misses the last document.
const kill = async n => {
  const child = running.get(http[n]);
  const closed = new Promise(done => child.once('close', done));
  child.kill('SIGKILL');
  await closed;
};
await kill(2);
assert.equal((await call(triple.port, 'PUT', '/items/_doc/late', {n: 1})).status, 201);
for (;;) {
  const states = await Promise.all([0, 1].map(state));
  if (states.every(one => one.applied === states[0].last && one.last === states[0].last)) break;
  await new Promise(done => setTimeout(done, 50));
}
await kill(0);
await kill(1);
await start(2);
const rescue = await cluster(1), salvage = ['--without-majority'];
refused(await tool(triple, rescue), /has no leader at rest/);
assert.equal((await call(rescue.port, 'HEAD', '/items')).status, 404);
const poor = await tool(triple, rescue, {flags: salvage});
assert.equal(poor.code, 0, poor.err);
assert.equal(JSON.parse(poor.out).documents, 300);
assert.equal((await call(rescue.port, 'GET', '/items/_doc/late')).status, 404);
assert.equal(JSON.parse(poor.out).salvaged.length, 1);
assert.equal((await call(rescue.port, 'PUT', '/items/_doc/new', {n: 3})).status, 201, 'the new group accepts writes');
// With member 2 back, the copy has the document that member 3 missed.
await start(1);
const better = await cluster(1);
const whole = await tool(triple, better, {flags: salvage});
assert.equal(whole.code, 0, whole.err);
assert.equal(JSON.parse(whole.out).documents, 301);
assert.equal((await call(better.port, 'GET', '/items/_doc/late')).status, 200);
refused(await tool(triple, better, {flags: ['--force']}), /usage/);

console.log(`Reshard checks passed: ${report.documents} documents from 2 to 3 shards (${expected.join(', ')}), killed at ${partial} and continued, versions and exact integers kept, 15 refusals, ${acknowledged.length} concurrent writes kept by --block, ${changes} changes during --live with ${flow.while_blocked.milliseconds} ms blocked${reborn ? ', 10 documents forgotten and created again' : ''}, one survivor of three copied into a new group`);
process.exit(0);
