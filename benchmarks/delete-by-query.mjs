// Start disposable loopback servers with fresh tokens and check that
// delete by query removes exactly the matching documents. Every expected
// result comes from the generated rows, not from the server. No existing
// server or data directory is accepted.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {chmodSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32',
  'Usage: node benchmarks/delete-by-query.mjs BINARY (Unix only)');
const root = mkdtempSync(join(tmpdir(), 'rustsearch-dbq-'));
const children = new Set();
process.on('exit', () => {
  for (const child of children) child.kill('SIGKILL');
  rmSync(root, {recursive: true, force: true});
});
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.once(signal, () => process.exit(1));

const token = () => randomBytes(32).toString('hex');
const tokens = {admin: token(), both: token(), reader: token(), writer: token(), other: token(), filtered: token()};
const grants = join(root, 'tokens');
writeFileSync(grants, [
  `${tokens.admin} admin`, `${tokens.both} read:items write:items`, `${tokens.reader} read:items`,
  `${tokens.writer} write:items`, `${tokens.other} read:other write:other`, `${tokens.filtered} filter:items:kind:odd`, ''
].join('\n'), {mode: 0o600});
chmodSync(grants, 0o600);

async function start(args) {
  const child = spawn(resolve(binary), [...args, '--bind', '127.0.0.1:0'], {stdio: ['ignore', 'pipe', 'ignore']});
  children.add(child);
  child.once('close', () => children.delete(child));
  const lines = createInterface({input: child.stdout});
  const greeting = (await lines[Symbol.asyncIterator]().next()).value;
  lines.close();
  const port = /^RustSearch listening on http:\/\/127\.0\.0\.1:(\d+)$/.exec(greeting ?? '')?.[1];
  assert.ok(port, 'server did not start');
  return {child, port};
}
async function stop(server) {
  const closed = new Promise(done => server.child.once('close', done));
  server.child.kill('SIGKILL');
  await closed;
}
async function send(server, bearer, method, path, body, type = 'application/json') {
  const response = await fetch(`http://127.0.0.1:${server.port}${path}`, {
    method, body: body === undefined ? undefined : typeof body === 'string' ? body : JSON.stringify(body),
    redirect: 'error', signal: AbortSignal.timeout(60000),
    headers: {...(bearer ? {authorization: `Bearer ${bearer}`} : {}), ...(body === undefined ? {} : {'content-type': type})}
  });
  const text = await response.text();
  let json = null;
  try { json = JSON.parse(text); } catch { /* refusals have no body */ }
  return {status: response.status, body: json, text};
}

const mapping = {mappings: {properties: {kind: {type: 'keyword'}, n: {type: 'long'}, label: {type: 'text'}}}};
const row = n => ({kind: n % 2 ? 'odd' : 'even', n, label: n % 7 === 0 ? 'seventh walrus' : 'plain zebra'});
async function load(server, bearer, index, count) {
  const created = await send(server, bearer, 'PUT', `/${index}`, mapping);
  assert.equal(created.status, 200, created.text);
  for (let from = 0; from < count; from += 2000) {
    let ndjson = '';
    for (let n = from; n < Math.min(count, from + 2000); n++) ndjson += `{"index":{"_id":"d${n}"}}\n${JSON.stringify(row(n))}\n`;
    const loaded = await send(server, bearer, 'POST', `/${index}/_bulk`, ndjson, 'application/x-ndjson');
    assert.equal(loaded.body?.errors, false, loaded.text);
  }
}
// The IDs a server holds, read through sorted pages.
async function stored(server, bearer, index) {
  const ids = [];
  let after;
  for (;;) {
    const page = await send(server, bearer, 'POST', `/${index}/_search`, {size: 1000, sort: [{n: 'asc'}, {_id: 'asc'}], ...(after ? {search_after: after} : {})});
    assert.equal(page.status, 200, page.text);
    if (page.body.hits.hits.length === 0) return ids;
    ids.push(...page.body.hits.hits.map(hit => hit._id));
    after = page.body.hits.hits.at(-1).sort;
  }
}
const expected = (count, gone) => [...Array(count).keys()].filter(n => !gone(n)).map(n => `d${n}`);
const shape = ['batches', 'deleted', 'failures', 'noops', 'requests_per_second', 'retries', 'throttled_millis', 'throttled_until_millis', 'timed_out', 'took', 'total', 'version_conflicts'];

try {
  const dir = join(root, 'data');
  let server = await start(['--data', dir, '--auth-file', grants]);
  const {admin, both} = tokens;
  await load(server, admin, 'items', 2500);
  await load(server, admin, 'other', 10);
  const path = '/items/_delete_by_query';

  // Nothing is deleted by a request that is refused.
  const refused = [
    [tokens.reader, 403, {query: {match_all: {}}}], [tokens.writer, 403, {query: {match_all: {}}}],
    [tokens.other, 403, {query: {match_all: {}}}], [tokens.filtered, 403, {query: {match_all: {}}}], [undefined, 401, {query: {match_all: {}}}],
    [both, 400, undefined], [both, 400, {}], [both, 400, {query: {match_all: {}}, size: 1}], [both, 400, {query: {no_such_query: {}}}],
    [both, 400, {query: {match_all: {}}, max_docs: 0}], [both, 400, {query: {match_all: {}}, max_docs: 10001}],
    [both, 400, {query: {match_all: {}}, max_docs: '5'}], [both, 400, {query: {term: {missing_field: 'x'}}}],
    [both, 400, [{query: {match_all: {}}}]], [both, 400, '{"query":']
  ];
  let refusals = 0;
  for (const [bearer, status, body] of refused) {
    const reply = await send(server, bearer, 'POST', path, body);
    assert.equal(reply.status, status, `${JSON.stringify(body)} ${reply.text}`);
    refusals++;
  }
  for (const query of ['?slices=2', '?scroll_size=0', '?scroll_size=10001', '?conflicts=maybe', '?max_docs=0', '?max_docs=10001', '?q=kind:odd', '?refresh=perhaps', '?max_docs=1&max_docs=2']) {
    const reply = await send(server, both, 'POST', path + query, {query: {match_all: {}}});
    assert.equal(reply.status, 400, `${query} ${reply.text}`);
    refusals++;
  }
  // Only an admin may let it run on.
  assert.equal((await send(server, both, 'POST', path + '?wait_for_completion=false', {query: {match_all: {}}})).status, 403);
  refusals++;
  for (const [method, target] of [['GET', path], ['PUT', path], ['DELETE', path], ['POST', path + '/x'], ['POST', '/_delete_by_query']]) {
    const reply = await send(server, admin, method, target, method === 'GET' ? undefined : {query: {match_all: {}}});
    assert.ok([400, 404, 405].includes(reply.status), `${method} ${target} returned ${reply.status}`);
    refusals++;
  }
  // A logical name can read more indexes than it writes to.
  const alias = await send(server, admin, 'POST', '/_aliases', {actions: [{add: {index: 'items', alias: 'current', is_write_index: true}}]});
  assert.equal(alias.status, 200, alias.text);
  assert.equal((await send(server, admin, 'GET', '/current/_count')).body.count, 2500);
  const logical = await send(server, admin, 'POST', '/current/_delete_by_query', {query: {match_all: {}}});
  assert.equal(logical.status, 400, logical.text);
  refusals += 3;
  assert.equal((await send(server, both, 'POST', '/other/_delete_by_query', {query: {match_all: {}}})).status, 403);
  assert.equal((await send(server, admin, 'POST', '/absent/_delete_by_query', {query: {match_all: {}}})).status, 404);
  assert.equal((await send(server, admin, 'GET', '/absent')).status, 404);
  assert.deepEqual(await stored(server, admin, 'items'), expected(2500, () => false));

  // A query that matches nothing deletes nothing.
  const none = await send(server, both, 'POST', path, {query: {term: {kind: 'neither'}}});
  assert.equal(none.status, 200, none.text);
  assert.deepEqual(Object.keys(none.body).sort(), shape);
  assert.deepEqual([none.body.total, none.body.deleted, none.body.batches, none.body.failures, none.body.version_conflicts, none.body.timed_out],
    [0, 0, 0, [], 0, false]);

  // Text match across two batches of the default size is not needed here:
  // 358 documents carry the word.
  const walrus = await send(server, both, 'POST', path, {query: {match: {label: 'walrus'}}});
  assert.deepEqual([walrus.status, walrus.body.total, walrus.body.deleted, walrus.body.batches], [200, 358, 358, 1]);
  let gone = n => n % 7 === 0;
  assert.deepEqual(await stored(server, admin, 'items'), expected(2500, gone));

  // A bool query over several batches, with a small batch size.
  const banded = await send(server, both, 'POST', path + '?scroll_size=100&refresh=true&conflicts=proceed',
    {query: {bool: {filter: [{term: {kind: 'odd'}}, {range: {n: {gte: 1000, lt: 2000}}}]}}});
  const band = n => n % 2 === 1 && n >= 1000 && n < 2000 && n % 7 !== 0;
  const banding = [...Array(2500).keys()].filter(band).length;
  assert.deepEqual([banded.status, banded.body.total, banded.body.deleted, banded.body.batches], [200, banding, banding, Math.ceil(banding / 100)]);
  const first = gone;
  gone = n => first(n) || band(n);
  assert.deepEqual(await stored(server, admin, 'items'), expected(2500, gone));
  assert.equal((await send(server, admin, 'GET', '/items/_count')).body.count, 2500 - 358 - banding);

  // max_docs stops after that many of the matching documents.
  const left = [...Array(2500).keys()].filter(n => !gone(n) && n % 2 === 0).length;
  for (const [url, body] of [['?max_docs=7', {query: {term: {kind: 'even'}}}], ['', {query: {term: {kind: 'even'}}, max_docs: 5}]]) {
    const capped = await send(server, both, 'POST', path + url, body);
    const cap = body.max_docs ?? 7;
    assert.deepEqual([capped.status, capped.body.total, capped.body.deleted, capped.body.batches], [200, cap, cap, 1], capped.text);
  }
  const evens = (await stored(server, admin, 'items')).filter(id => Number(id.slice(1)) % 2 === 0);
  assert.equal(evens.length, left - 12);
  assert.equal((await send(server, admin, 'POST', '/items/_count', {query: {term: {kind: 'even'}}})).body.count, left - 12);

  // A deleted ID can be written again and continues its version.
  const before = (await stored(server, admin, 'items')).length;
  const again = await send(server, both, 'PUT', '/items/_doc/d7', row(7));
  assert.deepEqual([again.status, again.body.result, again.body._version], [201, 'created', 3]);
  assert.equal((await send(server, admin, 'GET', '/items/_doc/d14')).status, 404);
  // The other index was never touched, and the result survives a restart.
  assert.equal((await send(server, admin, 'GET', '/other/_count')).body.count, 10);
  const kept = await stored(server, admin, 'items');
  assert.equal(kept.length, before + 1);
  await stop(server);
  server = await start(['--data', dir, '--auth-file', grants]);
  assert.deepEqual(await stored(server, admin, 'items'), kept);

  // More matching documents than one request may delete is refused whole.
  await load(server, admin, 'many', 35000);
  const all = {query: {match_all: {}}};
  const sweep = '/many/_delete_by_query';
  const over = await send(server, admin, 'POST', sweep, all);
  assert.equal(over.status, 400, over.text);
  assert.equal((await send(server, admin, 'GET', '/many/_count')).body.count, 35000);
  // An index remembers 32768 deletions for a minute. A sweep that needs
  // more room stops with 429 between two batches and can be repeated.
  let remaining = 35000, busy = 0;
  const begun = Date.now();
  for (let round = 0; round < 4; round++) {
    const reply = await send(server, admin, 'POST', sweep + '?max_docs=10000', all);
    const count = (await send(server, admin, 'GET', '/many/_count')).body.count;
    if (reply.status === 200) {
      assert.deepEqual([reply.body.total, reply.body.deleted, reply.body.batches], [Math.min(10000, remaining), Math.min(10000, remaining), Math.ceil(Math.min(10000, remaining) / 1000)]);
      assert.equal(count, remaining - reply.body.deleted);
    } else {
      assert.deepEqual([reply.status, reply.body.error.type], [429, 'busy'], reply.text);
      // Whole batches only, and never more than the history holds. After a
      // minute on a slow machine the first deletions have made room again.
      assert.equal((remaining - count) % 1000, 0);
      if (Date.now() - begun < 60000) assert.ok(35000 - count <= 32768);
      busy++;
    }
    remaining = count;
  }
  assert.equal((await stored(server, admin, 'many')).length, remaining);
  await stop(server);

  // Writers that run next to a delete never lose an acknowledged document
  // that does not match, and no matching document of before the request
  // survives it.
  server = await start(['--data', join(root, 'busy')]);
  await load(server, undefined, 'items', 3000);
  let writing = true;
  const written = [];
  const writers = [0, 1, 2].map(async lane => {
    for (let n = 0; writing; n++) {
      const id = `new-${lane}-${n}`;
      const reply = await send(server, undefined, 'PUT', `/items/_doc/${id}`, {kind: 'fresh', n: 100000 + n, label: 'plain zebra'});
      if (reply.status === 201) written.push(id);
      else assert.equal(reply.status, 429, reply.text);
    }
  });
  const swept = await send(server, undefined, 'POST', path + '?scroll_size=250', {query: {term: {kind: 'odd'}}});
  assert.deepEqual([swept.status, swept.body.total, swept.body.deleted, swept.body.version_conflicts], [200, 1500, 1500, 0], swept.text);
  writing = false;
  await Promise.all(writers);
  const final = new Set(await stored(server, undefined, 'items'));
  for (let n = 0; n < 3000; n++) assert.equal(final.has(`d${n}`), n % 2 === 0, `d${n}`);
  for (const id of written) assert.ok(final.has(id), `${id} was acknowledged and is gone`);
  assert.equal(final.size, 1500 + written.length);
  await stop(server);

  // With the transaction log every batch is logged before its commit and
  // the result survives a kill.
  const logged = join(root, 'logged');
  server = await start(['--data', logged, '--translog']);
  await load(server, undefined, 'items', 600);
  const tail = await send(server, undefined, 'POST', path + '?scroll_size=100', {query: {range: {n: {gte: 250}}}});
  assert.deepEqual([tail.status, tail.body.deleted, tail.body.batches], [200, 350, 4], tail.text);
  await stop(server);
  server = await start(['--data', logged, '--translog']);
  assert.deepEqual(await stored(server, undefined, 'items'), expected(600, n => n >= 250));
  await stop(server);

  console.log(`Delete by query passed: ${refusals} refusals without a change, 5 deletions checked against generated rows, a restart, the 10000 limit with ${busy} sweeps stopped by the deletion history and ${written.length} concurrent writes kept`);
} finally {
  for (const child of children) child.kill('SIGKILL');
}
