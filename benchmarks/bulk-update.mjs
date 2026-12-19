// Start one disposable loopback server with fresh tokens and check the
// update action of bulk requests. No existing server is accepted.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {chmodSync, existsSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32',
  'Usage: node benchmarks/bulk-update.mjs BINARY (Unix only)');
const root = mkdtempSync(join(tmpdir(), 'rustsearch-bulk-update-'));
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
const data = join(root, 'data');

let port;
async function start() {
  child = spawn(resolve(binary), ['--data', data, '--bind', '127.0.0.1:0', '--auth-file', grants], {stdio: ['ignore', 'pipe', 'ignore']});
  const lines = createInterface({input: child.stdout});
  const greeting = (await lines[Symbol.asyncIterator]().next()).value;
  lines.close();
  port = /^RustSearch listening on http:\/\/127\.0\.0\.1:(\d+)$/.exec(greeting ?? '')?.[1];
  assert.ok(port, 'server did not start');
}
async function stop() {
  const closed = new Promise(done => child.once('exit', done));
  child.kill('SIGKILL');
  await closed;
  child = undefined;
}

let requests = 0;
async function send(bearer, method, path, body) {
  requests++;
  const ndjson = Array.isArray(body);
  const response = await fetch(`http://127.0.0.1:${port}${path}`, {
    method, redirect: 'error', signal: AbortSignal.timeout(20000),
    body: body === undefined ? undefined : ndjson ? body.map(line => JSON.stringify(line) + '\n').join('') : JSON.stringify(body),
    headers: {authorization: `Bearer ${bearer}`, ...(body === undefined ? {} : {'content-type': ndjson ? 'application/x-ndjson' : 'application/json'})}
  });
  const text = await response.text();
  let json = null;
  try { json = JSON.parse(text); } catch { /* refusals have no body */ }
  return {status: response.status, body: json, text};
}
const {admin, writer, reader} = tokens;
// Every stored document of an index as {id: [version, source]}.
async function stored(index) {
  const page = await send(admin, 'POST', `/${index}/_search`, {size: 1000, query: {match_all: {}}});
  assert.equal(page.status, 200, page.text);
  const ids = page.body.hits.hits.map(hit => hit._id).sort();
  if (ids.length === 0) return {};
  const rows = [];
  for (let at = 0; at < ids.length; at += 200) {
    const docs = await send(admin, 'POST', `/${index}/_mget`, {ids: ids.slice(at, at + 200)});
    assert.equal(docs.status, 200, docs.text);
    rows.push(...docs.body.docs.map(doc => [doc._id, [doc._version, doc._source]]));
  }
  return Object.fromEntries(rows);
}
const outcome = item => {
  const [[op, row]] = Object.entries(item);
  return [op, row.status, row.result ?? row.error.type, row._version];
};

await start();
const mapping = {mappings: {properties: {n: {type: 'long'}, label: {type: 'keyword'}, owner: {properties: {name: {type: 'keyword'}, team: {type: 'keyword'}}}}}};
for (const index of ['items', 'other']) assert.equal((await send(admin, 'PUT', `/${index}`, mapping)).status, 200);
const seed = await send(writer, 'POST', '/items/_bulk', [
  {index: {_id: 'a'}}, {n: 1, label: 'one', owner: {name: 'ann'}},
  {index: {_id: 'b'}}, {n: 2, label: 'two'},
  {index: {_id: 'c'}}, {n: 3, label: 'three'},
  {index: {_id: 'd'}}, {n: 4},
  {index: {_id: 'k'}}, {n: 0}
]);
assert.deepEqual([seed.status, seed.body.errors], [200, false], seed.text);
let expected = {a: [1, {n: 1, label: 'one', owner: {name: 'ann'}}], b: [1, {n: 2, label: 'two'}], c: [1, {n: 3, label: 'three'}], d: [1, {n: 4}], k: [1, {n: 0}]};
assert.deepEqual(await stored('items'), expected);

// 1. One batch mixes every action. Items answer in request order.
const mixed = await send(writer, 'POST', '/items/_bulk', [
  {update: {_id: 'a'}}, {doc: {label: 'uno', owner: {team: 'west'}}},
  {update: {_id: 'missing'}}, {doc: {n: 9}},
  {update: {_id: 'e'}}, {doc: {n: 5, label: 'five'}, doc_as_upsert: true},
  {update: {_id: 'f'}}, {doc: {label: 'ignored'}, upsert: {n: 6}},
  {update: {_id: 'b'}}, {doc: {n: 20}, upsert: {n: 99, label: 'unused'}},
  {update: {_id: 'g'}}, {doc: {n: 7}, upsert: {n: 70}, doc_as_upsert: true},
  {delete: {_id: 'c'}},
  {index: {_id: 'h'}}, {n: 8},
  {update: {_id: 'd'}}, {doc: {n: 'not a number'}},
  {create: {_id: 'k'}}, {n: 100}
]);
assert.equal(mixed.status, 200, mixed.text);
assert.equal(mixed.body.errors, true);
assert.deepEqual(mixed.body.items.map(outcome), [
  ['update', 200, 'updated', 2],
  ['update', 404, 'document_missing_exception', undefined],
  ['update', 201, 'created', 1],
  ['update', 201, 'created', 1],
  ['update', 200, 'updated', 2],
  ['update', 201, 'created', 1],
  ['delete', 200, 'deleted', 2],
  ['index', 201, 'created', 1],
  ['update', 400, 'mapper_parsing_exception', undefined],
  ['create', 409, 'version_conflict_engine_exception', undefined]
]);
expected = {
  a: [2, {n: 1, label: 'uno', owner: {name: 'ann', team: 'west'}}], b: [2, {n: 20, label: 'two'}], d: [1, {n: 4}], k: [1, {n: 0}],
  e: [1, {n: 5, label: 'five'}], f: [1, {n: 6}], g: [1, {n: 7}], h: [1, {n: 8}]
};
assert.deepEqual(await stored('items'), expected);
// A successful update item carries the revision pair of the new version.
const pair = mixed.body.items[0].update;
const read = (await send(admin, 'GET', '/items/_doc/a')).body;
assert.deepEqual([pair._seq_no, pair._primary_term], [read._seq_no, read._primary_term]);

// 2. A revision guard protects an update item. A stale one is a 409 item.
const guarded = await send(writer, 'POST', '/items/_bulk', [
  {update: {_id: 'a', if_seq_no: read._seq_no, if_primary_term: read._primary_term}}, {doc: {n: 11}},
  {update: {_id: 'b', if_seq_no: read._seq_no, if_primary_term: read._primary_term}}, {doc: {n: 21}},
  {update: {_id: 'nobody', if_seq_no: 0, if_primary_term: 1}}, {doc: {n: 1}, doc_as_upsert: true}
]);
assert.equal(guarded.status, 200, guarded.text);
assert.deepEqual(guarded.body.items.map(outcome), [
  ['update', 200, 'updated', 3],
  ['update', 409, 'version_conflict_engine_exception', undefined],
  ['update', 409, 'version_conflict_engine_exception', undefined]
]);
expected.a = [3, {n: 11, label: 'uno', owner: {name: 'ann', team: 'west'}}];
assert.deepEqual(await stored('items'), expected);

// 3. A deleted ID continues its version when an upsert brings it back.
const back = await send(writer, 'POST', '/items/_bulk', [{update: {_id: 'c'}}, {doc: {n: 30}, doc_as_upsert: true}]);
assert.deepEqual(back.body.items.map(outcome), [['update', 201, 'created', 3]]);
expected.c = [3, {n: 30}];

// 4. Requests that are refused whole change nothing.
const refused = [
  [[{update: {_id: 'a'}}, {n: 1}], 400],
  [[{update: {_id: 'a'}}, {doc: [1]}], 400],
  [[{update: {_id: 'a'}}, {doc: {n: 1}, doc_as_upsert: 'yes'}], 400],
  [[{update: {_id: 'a'}}, {doc: {n: 1}, upsert: 'x'}], 400],
  [[{update: {_id: 'a'}}, {upsert: {n: 1}}], 400],
  [[{update: {_id: 'a'}}, {doc: {n: 1}, detect_noop: true}], 400],
  [[{update: {_id: 'a'}}, {script: {source: 'ctx._source.n += params.delta', params: {delta: 1}}}], 400],
  [[{update: {_id: 'a'}}], 400],
  [[{update: {}}, {doc: {n: 1}, doc_as_upsert: true}], 400],
  [[{update: {_id: 'a', version: 9, version_type: 'external'}}, {doc: {n: 1}}], 400],
  [[{update: {_id: 'a', if_seq_no: 1}}, {doc: {n: 1}}], 400],
  [[{update: {_id: 'a', retry_on_conflict: 3}}, {doc: {n: 1}}], 400],
  [[{index: {_id: 'a'}}, {n: 1}, {update: {_id: 'a'}}, {doc: {n: 2}}], 400],
  [[{update: {_id: 'a'}}, {doc: {n: 1}}, {update: {_id: 'a'}}, {doc: {n: 2}}], 400],
  [[{index: {_id: 'z1'}}, {n: 1}, {update: {_id: 'a'}}, {doc: []}], 400]
];
for (const [lines, status] of refused) {
  const reply = await send(writer, 'POST', '/items/_bulk', lines);
  assert.equal(reply.status, status, `${JSON.stringify(lines)} ${reply.text}`);
}
assert.equal((await send(reader, 'POST', '/items/_bulk', [{update: {_id: 'a'}}, {doc: {n: 1}}])).status, 403);
assert.equal((await send(writer, 'POST', '/other/_bulk', [{update: {_id: 'a'}}, {doc: {n: 1}, doc_as_upsert: true}])).status, 403);
// A pipeline is not applied to a merge, so the combination is refused.
assert.equal((await send(admin, 'PUT', '/_ingest/pipeline/upper', {processors: [{uppercase: {field: 'label'}}]})).status, 200);
const piped = await send(admin, 'POST', '/items/_bulk?pipeline=upper', [{update: {_id: 'a'}}, {doc: {label: 'x'}}]);
assert.equal(piped.status, 400, piped.text);
// An index of a resumable import and a data stream take whole documents only.
const importId = randomBytes(32).toString('hex');
const guardedMapping = {mappings: {...mapping.mappings, _meta: {rustsearch_import_id: importId}}};
assert.equal((await send(admin, 'PUT', '/loading', guardedMapping)).status, 200);
for (const lines of [[{update: {_id: 'a'}}, {doc: {n: 1}, doc_as_upsert: true}], [{index: {_id: 'b'}}, {n: 1}, {update: {_id: 'a'}}, {doc: {n: 1}, doc_as_upsert: true}]]) {
  const reply = await send(admin, 'POST', '/loading/_bulk', lines);
  assert.equal(reply.status, 400, reply.text);
}
assert.deepEqual(await stored('loading'), {});
const template = {index_patterns: ['events'], data_stream: {}, template: {mappings: {properties: {'@timestamp': {type: 'date'}, n: {type: 'long'}}}}};
assert.equal((await send(admin, 'PUT', '/_index_template/events', template)).status, 200);
assert.equal((await send(admin, 'PUT', '/_data_stream/events')).status, 200);
const streamed = await send(admin, 'POST', '/events/_bulk', [{update: {_id: 'a'}}, {doc: {'@timestamp': '2026-03-19T13:45:00Z', n: 1}, doc_as_upsert: true}]);
assert.equal(streamed.status, 400, streamed.text);
assert.equal((await send(admin, 'POST', '/events/_count', {query: {match_all: {}}})).body.count, 0);
// An update never creates an index.
const absent = await send(admin, 'POST', '/fresh/_bulk', [{index: {_id: 'x'}}, {n: 1}, {update: {_id: 'y'}}, {doc: {n: 2}, doc_as_upsert: true}]);
assert.equal(absent.status, 404, absent.text);
assert.equal((await send(admin, 'GET', '/fresh/_mapping')).status, 404);
assert.ok(!existsSync(join(data, 'index-fresh')));
assert.deepEqual(await stored('items'), expected);
assert.deepEqual(await stored('other'), {});

// 5. The global route groups update items per index.
const global = await send(admin, 'POST', '/_bulk', [
  {update: {_index: 'other', _id: 'o1'}}, {doc: {n: 1}, doc_as_upsert: true},
  {update: {_index: 'items', _id: 'a'}}, {doc: {label: 'eins'}},
  {update: {_index: 'other', _id: 'o2'}}, {doc: {n: 2}},
  {index: {_index: 'other', _id: 'o3'}}, {n: 3}
]);
assert.equal(global.status, 200, global.text);
assert.deepEqual(global.body.items.map(outcome), [
  ['update', 201, 'created', 1], ['update', 200, 'updated', 4], ['update', 404, 'document_missing_exception', undefined], ['index', 201, 'created', 1]
]);
expected.a = [4, {n: 11, label: 'eins', owner: {name: 'ann', team: 'west'}}];
assert.deepEqual(await stored('items'), expected);
assert.deepEqual(await stored('other'), {o1: [1, {n: 1}], o3: [1, {n: 3}]});

// 6. A larger batch: every second document is updated, the rest upserted.
const many = [];
for (let n = 0; n < 400; n++) many.push({index: {_id: `m${n}`}}, {n, label: 'old'});
assert.equal((await send(writer, 'POST', '/items/_bulk', many)).body.errors, false);
const patch = [];
for (let n = 0; n < 800; n += 2) patch.push({update: {_id: `m${n}`}}, {doc: {label: 'new'}, upsert: {n, label: 'made'}});
const patched = await send(writer, 'POST', '/items/_bulk', patch);
assert.equal(patched.body.errors, false, patched.text);
for (let n = 0; n < 400; n++) expected[`m${n}`] = n % 2 === 0 ? [2, {n, label: 'new'}] : [1, {n, label: 'old'}];
for (let n = 400; n < 800; n += 2) expected[`m${n}`] = [1, {n, label: 'made'}];
assert.deepEqual(await stored('items'), expected);
const count = await send(admin, 'POST', '/items/_count', {query: {term: {label: 'new'}}});
assert.equal(count.body.count, 200);

// 7. The same state after a kill and reopen.
await stop();
await start();
assert.deepEqual(await stored('items'), expected);
assert.deepEqual(await stored('other'), {o1: [1, {n: 1}], o3: [1, {n: 3}]});
console.log(`Bulk update passed: merges, upserts, guards, ${refused.length + 7} refused requests and a restart over ${requests} requests`);
await stop();
