// Start a disposable loopback server with fresh tokens and check that update
// by query rewrites exactly the matching documents, refuses without writing
// and keeps its result across a restart. Expected values come from the
// generated rows. No existing server or data directory is accepted.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {chmodSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32',
  'Usage: node benchmarks/update-by-query.mjs BINARY (Unix only)');
const root = mkdtempSync(join(tmpdir(), 'rustsearch-ubq-'));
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

async function start(dir) {
  const child = spawn(resolve(binary), ['--data', dir, '--auth-file', grants, '--bind', '127.0.0.1:0'], {stdio: ['ignore', 'pipe', 'ignore']});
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

const count = 2500;
const row = n => ({kind: n % 2 ? 'odd' : 'even', n});
async function load(server, index, rows) {
  assert.equal((await send(server, tokens.admin, 'PUT', `/${index}`, {mappings: {properties: {kind: {type: 'keyword'}, n: {type: 'long'}, tag: {type: 'keyword'}}}})).status, 200);
  let ndjson = '';
  for (let n = 0; n < rows; n++) ndjson += `{"index":{"_id":"d${n}"}}\n${JSON.stringify(row(n))}\n`;
  const loaded = await send(server, tokens.admin, 'POST', `/${index}/_bulk?refresh=true`, ndjson, 'application/x-ndjson');
  assert.equal(loaded.body?.errors, false, loaded.text);
}
// Every stored value of n, by ID, read through sorted pages.
async function values(server) {
  const seen = {};
  let after;
  for (;;) {
    const page = await send(server, tokens.admin, 'POST', '/items/_search',
      {size: 1000, sort: [{n: 'asc'}, {_id: 'asc'}], ...(after ? {search_after: after} : {})});
    assert.equal(page.status, 200, page.text);
    if (page.body.hits.hits.length === 0) return seen;
    for (const hit of page.body.hits.hits) seen[hit._id] = hit._source.n;
    after = page.body.hits.hits.at(-1).sort;
  }
}
const expected = shift => Object.fromEntries([...Array(count).keys()].map(n => [`d${n}`, n + shift(n)]));
const increment = delta => ({source: 'ctx._source.n += params.delta', lang: 'painless', params: {delta}});

try {
  const dir = join(root, 'data');
  let server = await start(dir);
  await load(server, 'items', count);
  await load(server, 'other', 10);
  const path = '/items/_update_by_query';
  const all = {script: increment(1)};

  // Nothing changes when a request is refused.
  const refused = [
    [tokens.reader, 403, all], [tokens.writer, 403, all], [tokens.other, 403, all], [tokens.filtered, 403, all], [undefined, 401, all],
    [tokens.both, 400, {script: {source: 'ctx._source.n *= 2', params: {delta: 1}}}],
    [tokens.both, 400, {script: {source: 'ctx._source.kind += params.delta', params: {delta: 1}}}],
    [tokens.both, 400, {script: {source: 'ctx._source.tag += params.delta', params: {delta: 1}}}],
    [tokens.both, 400, {script: {source: 'ctx._source.n += params.delta', params: {delta: 1}, lang: 'mustache'}}],
    [tokens.both, 400, {query: {match_all: {}}, max_docs: 0}], [tokens.both, 400, {query: {match_all: {}}, max_docs: 10001}],
    [tokens.both, 400, {query: {match_all: {}}, size: 1}], [tokens.both, 400, {query: {no_such_query: {}}}],
    [tokens.both, 400, {query: {match_all: {}}, conflicts: 'proceed'}], [tokens.both, 400, [all]], [tokens.both, 400, '{"script":']
  ];
  for (const [bearer, status, body] of refused) {
    const reply = await send(server, bearer, 'POST', path, body);
    assert.equal(reply.status, status, `${JSON.stringify(body)} ${reply.text}`);
  }
  for (const query of ['?slices=2', '?scroll_size=0', '?scroll_size=10001', '?conflicts=maybe',
    '?max_docs=0', '?max_docs=10001', '?q=kind:odd', '?max_docs=1&max_docs=2']) {
    const reply = await send(server, tokens.both, 'POST', path + query, all);
    assert.equal(reply.status, 400, `${query} ${reply.text}`);
  }
  // Only an admin may let it run on.
  assert.equal((await send(server, tokens.both, 'POST', path + '?wait_for_completion=false', all)).status, 403);
  // Only an admin may name a pipeline, and this route takes none.
  assert.equal((await send(server, tokens.both, 'POST', path + '?pipeline=x', all)).status, 403);
  assert.equal((await send(server, tokens.admin, 'POST', path + '?pipeline=x', all)).status, 400);
  const alias = await send(server, tokens.admin, 'POST', '/_aliases', {actions: [{add: {index: 'items', alias: 'current', is_write_index: true}}]});
  assert.equal(alias.status, 200, alias.text);
  assert.equal((await send(server, tokens.admin, 'POST', '/current/_update_by_query', all)).status, 400);
  assert.equal((await send(server, tokens.admin, 'POST', '/absent/_update_by_query', all)).status, 404);
  assert.equal((await send(server, tokens.admin, 'GET', '/absent')).status, 404);
  assert.deepEqual(await values(server), expected(() => 0));

  // An increment over several batches changes only the matching rows.
  const odd = await send(server, tokens.both, 'POST', path + '?scroll_size=300&refresh=true&conflicts=proceed',
    {query: {term: {kind: 'odd'}}, script: increment(1000)});
  assert.deepEqual([odd.status, odd.body.total, odd.body.updated, odd.body.batches], [200, count / 2, count / 2, Math.ceil(count / 2 / 300)], odd.text);
  const first = n => n % 2 ? 1000 : 0;
  assert.deepEqual(await values(server), expected(first));
  // A range query, so the rows found depend on the last change.
  const band = await send(server, tokens.both, 'POST', path + '?refresh=true',
    {query: {range: {n: {gte: 1000, lt: 2000}}}, script: increment(-1)});
  const inBand = n => n + first(n) >= 1000 && n + first(n) < 2000;
  const banded = [...Array(count).keys()].filter(inBand).length;
  assert.deepEqual([band.status, band.body.total, band.body.updated], [200, banded, banded], band.text);
  const second = n => first(n) - (inBand(n) ? 1 : 0);
  assert.deepEqual(await values(server), expected(second));
  // A plain rewrite keeps the source and moves the version.
  const before = (await send(server, tokens.admin, 'GET', '/items/_doc/d4')).body;
  const plain = await send(server, tokens.both, 'POST', path + '?max_docs=10000', {query: {ids: {values: ['d4']}}});
  assert.deepEqual([plain.status, plain.body.updated], [200, 1], plain.text);
  const after = (await send(server, tokens.admin, 'GET', '/items/_doc/d4')).body;
  assert.deepEqual([after._source, after._version], [before._source, before._version + 1]);
  // Overflow refuses the whole request.
  const big = await send(server, tokens.both, 'POST', path, {query: {match_all: {}}, script: {source: 'ctx._source.n += params.delta', params: {delta: 9223372036854775000}}});
  assert.equal(big.status, 400, big.text);
  assert.deepEqual(await values(server), expected(second));

  // The other index was never touched, and the result survives a restart.
  assert.equal((await send(server, tokens.admin, 'POST', '/other/_count', {query: {range: {n: {gte: 10}}}})).body.count, 0);
  await stop(server);
  server = await start(dir);
  assert.deepEqual(await values(server), expected(second));
  console.log(`update by query: ${refused.length + 15} refusals, ${count / 2 + banded + 1} rewrites in sorted checks and restart passed`);
} finally {
  for (const child of children) child.kill('SIGKILL');
}
