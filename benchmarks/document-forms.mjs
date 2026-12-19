// Start one disposable loopback server with fresh tokens and check three
// request forms that clients send for single documents: POST with an ID,
// op_type and upserts on a partial update. No existing server is accepted.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {chmodSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32',
  'Usage: node benchmarks/document-forms.mjs BINARY (Unix only)');
const root = mkdtempSync(join(tmpdir(), 'rustsearch-forms-'));
let child;
process.on('exit', () => {
  child?.kill('SIGKILL');
  rmSync(root, {recursive: true, force: true});
});
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.once(signal, () => process.exit(1));

const token = () => randomBytes(32).toString('hex');
const tokens = {admin: token(), writer: token(), reader: token()};
const grants = join(root, 'tokens');
writeFileSync(grants, `${tokens.admin} admin\n${tokens.writer} write:items\n${tokens.reader} read:items\n`, {mode: 0o600});
chmodSync(grants, 0o600);

child = spawn(resolve(binary), ['--data', join(root, 'data'), '--bind', '127.0.0.1:0', '--auth-file', grants], {stdio: ['ignore', 'pipe', 'ignore']});
const lines = createInterface({input: child.stdout});
const greeting = (await lines[Symbol.asyncIterator]().next()).value;
lines.close();
const port = /^RustSearch listening on http:\/\/127\.0\.0\.1:(\d+)$/.exec(greeting ?? '')?.[1];
assert.ok(port, 'server did not start');

let requests = 0;
async function send(bearer, method, path, body) {
  requests++;
  const response = await fetch(`http://127.0.0.1:${port}${path}`, {
    method, body: body === undefined ? undefined : typeof body === 'string' ? body : JSON.stringify(body),
    redirect: 'error', signal: AbortSignal.timeout(20000),
    headers: {authorization: `Bearer ${bearer}`, ...(body === undefined ? {} : {'content-type': 'application/json'})}
  });
  const text = await response.text();
  let json = null;
  try { json = JSON.parse(text); } catch { /* refusals have no body */ }
  return {status: response.status, body: json, text};
}
const {admin, writer, reader} = tokens;
const source = async id => {
  const doc = await send(admin, 'GET', `/items/_doc/${id}`);
  return doc.status === 200 ? [doc.body._version, doc.body._source] : doc.status;
};
const outcome = reply => [reply.status, reply.body?.result, reply.body?._version];

const mapping = {mappings: {properties: {n: {type: 'long'}, label: {type: 'keyword'}, owner: {properties: {name: {type: 'keyword'}, team: {type: 'keyword'}}}}}};
assert.equal((await send(admin, 'PUT', '/items', mapping)).status, 200);

// 1. POST with an ID stores the document like PUT does.
assert.deepEqual(outcome(await send(writer, 'POST', '/items/_doc/a', {n: 1, label: 'first'})), [201, 'created', 1]);
assert.deepEqual(outcome(await send(writer, 'POST', '/items/_doc/a', {n: 2})), [200, 'updated', 2]);
// The whole document is replaced, not merged.
assert.deepEqual(await source('a'), [2, {n: 2}]);
assert.deepEqual(outcome(await send(writer, 'PUT', '/items/_doc/a', {n: 3, label: 'third'})), [200, 'updated', 3]);
const seen = await send(admin, 'GET', '/items/_doc/a');
const guard = `if_seq_no=${seen.body._seq_no}&if_primary_term=${seen.body._primary_term}`;
assert.deepEqual(outcome(await send(writer, 'POST', `/items/_doc/a?${guard}`, {n: 4})), [200, 'updated', 4]);
assert.equal((await send(writer, 'POST', `/items/_doc/a?${guard}`, {n: 5})).status, 409);
assert.deepEqual(await source('a'), [4, {n: 4}]);
assert.equal((await send(reader, 'POST', '/items/_doc/a', {n: 9})).status, 403);
assert.equal((await send(writer, 'POST', '/other/_doc/a', {n: 9})).status, 403);
assert.equal((await send(writer, 'POST', '/items/_doc/a', '{"n":')).status, 400);
assert.equal((await send(writer, 'POST', '/items/_doc/a', {n: 'not a number'})).status, 400);
assert.deepEqual(await source('a'), [4, {n: 4}]);
// Without an ID the server still chooses one, every time a new one.
const generated = [await send(writer, 'POST', '/items/_doc', {n: 50}), await send(writer, 'POST', '/items/_doc', {n: 50})];
assert.deepEqual(generated.map(reply => reply.status), [201, 201]);
assert.notEqual(generated[0].body._id, generated[1].body._id);

// 2. op_type=create never replaces a document.
assert.deepEqual(outcome(await send(writer, 'PUT', '/items/_doc/b?op_type=create', {n: 10})), [201, 'created', 1]);
for (const method of ['PUT', 'POST']) {
  const again = await send(writer, method, '/items/_doc/b?op_type=create', {n: 11});
  assert.equal(again.status, 409, again.text);
}
assert.deepEqual(await source('b'), [1, {n: 10}]);
assert.deepEqual(outcome(await send(writer, 'POST', '/items/_doc/c?op_type=create', {n: 12})), [201, 'created', 1]);
assert.deepEqual(outcome(await send(writer, 'PUT', '/items/_doc/b?op_type=index', {n: 13})), [200, 'updated', 2]);
assert.deepEqual(outcome(await send(writer, 'POST', '/items/_doc?op_type=create', {n: 14})).slice(0, 2), [201, 'created']);
for (const path of ['/items/_doc/b?op_type=update', '/items/_doc/b?op_type=create&op_type=create', '/items/_doc/b?op_type=', '/items/_create/d?op_type=index',
  '/items/_doc/b?op_type=create&version=7&version_type=external', '/items/_doc/d?op_type=create&if_seq_no=0&if_primary_term=1']) {
  const reply = await send(writer, 'PUT', path, {n: 99});
  assert.equal(reply.status, 400, `${path} ${reply.text}`);
}
assert.equal((await send(writer, 'DELETE', '/items/_doc/b?op_type=create')).status, 400);
assert.equal((await send(writer, 'POST', '/items/_update/b?op_type=create', {doc: {n: 1}})).status, 400);
assert.deepEqual(await source('b'), [2, {n: 13}]);
assert.equal(await source('d'), 404);

// 3. A partial update can create the document when it is missing.
const update = (id, body, query = '') => send(writer, 'POST', `/items/_update/${id}${query}`, body);
assert.equal((await update('u1', {doc: {n: 1}})).status, 404);
assert.equal((await update('u1', {doc: {n: 1}, doc_as_upsert: false})).status, 404);
assert.equal(await source('u1'), 404);
assert.deepEqual(outcome(await update('u1', {doc: {n: 1, owner: {name: 'ann'}}, doc_as_upsert: true})), [201, 'created', 1]);
assert.deepEqual(await source('u1'), [1, {n: 1, owner: {name: 'ann'}}]);
// Once it exists the same request merges.
assert.deepEqual(outcome(await update('u1', {doc: {label: 'x', owner: {team: 'west'}}, doc_as_upsert: true})), [200, 'updated', 2]);
assert.deepEqual(await source('u1'), [2, {n: 1, label: 'x', owner: {name: 'ann', team: 'west'}}]);
// A separate upsert document is stored as it is, without the doc.
assert.deepEqual(outcome(await update('u2', {doc: {label: 'merged'}, upsert: {n: 7}})), [201, 'created', 1]);
assert.deepEqual(await source('u2'), [1, {n: 7}]);
assert.deepEqual(outcome(await update('u2', {doc: {label: 'merged'}, upsert: {n: 8}})), [200, 'updated', 2]);
assert.deepEqual(await source('u2'), [2, {n: 7, label: 'merged'}]);
// With both, the doc is the document to create.
assert.deepEqual(outcome(await update('u3', {doc: {n: 1}, upsert: {n: 2}, doc_as_upsert: true})), [201, 'created', 1]);
assert.deepEqual(await source('u3'), [1, {n: 1}]);
// A deleted ID continues its version when an upsert brings it back.
assert.equal((await send(writer, 'DELETE', '/items/_doc/u3')).status, 200);
assert.deepEqual(outcome(await update('u3', {doc: {n: 5}, doc_as_upsert: true})), [201, 'created', 3]);
// A revision guard cannot match a missing document.
assert.equal((await update('u4', {doc: {n: 1}, doc_as_upsert: true}, '?if_seq_no=0&if_primary_term=1')).status, 409);
assert.equal(await source('u4'), 404);
// Malformed forms change nothing.
for (const body of [{doc: {n: 1}, doc_as_upsert: 'true'}, {doc: {n: 1}, doc_as_upsert: 1}, {doc: {n: 1}, upsert: [1]}, {doc: {n: 1}, upsert: 'x'},
  {upsert: {n: 1}}, {doc_as_upsert: true}, {doc: [1], doc_as_upsert: true}, {doc: {n: 1}, upsert: {n: 1}, extra: 1},
  {doc: {n: 'text'}, doc_as_upsert: true}, {doc: {n: 1}, upsert: {unknown_field: {deep: [1, 'a']}, n: 'text'}}]) {
  const reply = await update('u5', body);
  assert.equal(reply.status, 400, `${JSON.stringify(body)} ${reply.text}`);
}
assert.equal(await source('u5'), 404);
// A script never creates a document, with or without an upsert.
for (const more of [{upsert: {n: 1}}, {scripted_upsert: true}, {doc_as_upsert: true}]) {
  const body = {script: {source: 'ctx._source.n += params.delta', params: {delta: 1}}, ...more};
  assert.equal((await update('u5', body)).status, 404, JSON.stringify(body));
  assert.equal((await update('u2', body)).status, 400, JSON.stringify(body));
}
assert.equal(await source('u5'), 404);
assert.deepEqual(await source('u2'), [2, {n: 7, label: 'merged'}]);
assert.equal((await send(reader, 'POST', '/items/_update/u6', {doc: {n: 1}, doc_as_upsert: true})).status, 403);
assert.equal(await source('u6'), 404);
// The scripted increment still needs an existing document.
assert.equal((await update('u7', {script: {source: 'ctx._source.n += params.delta', params: {delta: 1}}})).status, 404);
assert.deepEqual(outcome(await update('u1', {script: {source: 'ctx._source.n += params.delta', params: {delta: 4}}})), [200, 'updated', 3]);
assert.equal((await source('u1'))[1].n, 5);

// Everything written is searchable and survives nothing else by accident.
const count = await send(admin, 'GET', '/items/_count');
assert.equal(count.body.count, 9);
console.log(`Document forms passed: POST with an ID, op_type and upserts over ${requests} requests`);
child.kill('SIGKILL');
