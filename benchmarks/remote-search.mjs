// Unix. A router over two shards that also searches two other clusters: "eu",
// a router over two shards of its own, and "us", one server. Compares merged
// answers with one server that holds the same documents. Starts only its own
// processes on fresh loopback data. No existing server is accepted.
import assert from 'node:assert/strict';
import {execFileSync, spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {request} from 'node:https';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32', 'Usage: node benchmarks/remote-search.mjs BINARY (Unix only)');
const root = mkdtempSync(join(tmpdir(), 'rustsearch-remote-'));
const children = new Set();
process.on('exit', () => {
  for (const child of children) child.kill('SIGKILL');
  rmSync(root, {recursive: true, force: true});
});
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.once(signal, () => process.exit(1));

async function freePort() {
  const server = createServer();
  const port = await new Promise((done, fail) => {
    server.once('error', fail);
    server.listen(0, '127.0.0.1', () => done(server.address().port));
  });
  await new Promise(done => server.close(done));
  return port;
}
async function start(args) {
  const port = await freePort();
  const child = spawn(resolve(binary), [...args, '--bind', `127.0.0.1:${port}`], {stdio: ['ignore', 'pipe', 'pipe']});
  children.add(child);
  let stderr = '';
  child.stderr.setEncoding('utf8').on('data', text => { stderr = (stderr + text).slice(-2000); });
  const stopped = new Promise(done => child.once('close', () => { children.delete(child); done(); }));
  const lines = createInterface({input: child.stdout});
  const line = await Promise.race([lines[Symbol.asyncIterator]().next().then(line => line.value), stopped, delay(60000)]);
  lines.close();
  assert.match(line ?? '', /listening on /, `process did not start: ${stderr}`);
  return {port, stop: () => { child.kill('SIGKILL'); return stopped; }};
}
const file = (name, text) => {
  const path = join(root, name);
  writeFileSync(path, text, {mode: 0o600});
  return path;
};
const [admin, reader] = [randomBytes(32).toString('hex'), randomBytes(32).toString('hex')];
const grants = file('tokens', `${admin} admin\n${reader} read:items\n`);
// The second cluster knows the reader for another index only.
const narrow = file('narrow', `${admin} admin\n${reader} read:other\n`);
const server = (name, tokens = grants) => start(['--data', join(root, name), '--auth-file', tokens]);
const router = (name, lines) => start(['--route', file(name, lines.join('\n'))]);
const at = node => `127.0.0.1:${node.port}`;

async function call(node, method, path, body, status = 200, token = admin) {
  const response = await fetch(`http://${at(node)}${path}`, {method, redirect: 'error', signal: AbortSignal.timeout(60000),
    body: body === undefined ? undefined : JSON.stringify(body),
    headers: {'content-type': 'application/json', authorization: `Bearer ${token}`}});
  const text = await response.text();
  assert.equal(response.status, status, `${method} ${path}: ${text}`);
  return text ? JSON.parse(text) : null;
}
const type = reply => reply.error.type;

try {
  const shards = await Promise.all(['a0', 'a1', 'b0', 'b1'].map(name => server(name)));
  const [us, single, gone] = await Promise.all([server('us'), server('single'), server('gone', narrow)]);
  const eu = await router('eu.txt', [`shard 0 ${at(shards[2])}`, `shard 1 ${at(shards[3])}`]);
  const home = await router('home.txt', [`shard 0 ${at(shards[0])}`, `shard 1 ${at(shards[1])}`,
    `remote eu ${at(eu)}`, `remote us ${at(us)}`, `remote gone ${at(gone)}`]);
  assert.equal((await call(home, 'GET', '/')).remotes, 3);

  const mappings = {properties: {n: {type: 'long'}, kind: {type: 'keyword'}, label: {type: 'text'}, price: {type: 'double'}}};
  for (const node of [home, eu, us, single]) await call(node, 'PUT', '/items', {mappings});
  await call(us, 'PUT', '/extra', {mappings});
  const places = [[home, 'items'], [eu, 'eu:items'], [us, 'us:items']];
  const where = new Map();
  for (let n = 0; n < 180; n++) {
    const doc = {n: n % 50, kind: `k${n % 7}`, label: n % 4 ? 'toner' : 'paper toner', ...(n % 5 ? {price: n / 4} : {})};
    const [node, index] = places[n % 3];
    await call(node, 'PUT', `/items/_doc/d${n}`, doc, 201);
    await call(single, 'PUT', `/items/_doc/d${n}`, doc, 201);
    where.set(`d${n}`, index);
  }
  const all = '/items,eu:items,us:items';
  const rows = hits => hits.map(hit => [hit._id, hit.sort, hit._source]);
  // Sorted pages, counts and aggregations are those of one server.
  for (const query of [{match_all: {}}, {term: {kind: 'k3'}}, {match: {label: 'paper'}}, {range: {price: {gte: 20}}}, {term: {kind: 'none'}}]) {
    for (const order of ['asc', 'desc']) for (const from of [0, 7, 60]) {
      const body = {query, from, size: 25, sort: [{n: order}]};
      const [merged, plain] = [await call(home, 'POST', `${all}/_search`, body), await call(single, 'POST', '/items/_search', body)];
      assert.deepEqual(rows(merged.hits.hits), rows(plain.hits.hits));
      assert.deepEqual(merged.hits.total, plain.hits.total);
      for (const hit of merged.hits.hits) assert.equal(hit._index, where.get(hit._id));
      assert.deepEqual(merged._clusters, {total: 3, successful: 3, skipped: 0});
      assert.deepEqual(merged._shards, {total: 5, successful: 5, failed: 0});
    }
    const counted = await call(home, 'POST', `${all}/_count`, {query});
    assert.equal(counted.count, (await call(single, 'POST', '/items/_count', {query})).count);
    assert.equal(counted._shards.total, 5);
  }
  const aggs = {kinds: {terms: {field: 'kind', size: 3}}, bands: {histogram: {field: 'n', interval: 10}}, price: {stats: {field: 'price'}},
    mean: {avg: {field: 'n'}}, few: {filter: {term: {kind: 'k1'}}, aggs: {top: {max: {field: 'n'}}}}};
  const pages = {pages: {composite: {size: 4, sources: [{k: {terms: {field: 'kind'}}}]}}};
  for (const each of [aggs, pages]) assert.deepEqual((await call(home, 'POST', `${all}/_search`, {size: 0, aggs: each})).aggregations,
    (await call(single, 'POST', '/items/_search', {size: 0, aggs: each})).aggregations);
  // Distinct counts need the values, which a server gives and a router does not.
  const distinct = {size: 0, aggs: {kinds: {terms: {field: 'kind'}, aggs: {ns: {cardinality: {field: 'kind'}}}}}};
  const pair = await call(home, 'POST', '/items,us:items/_search', distinct);
  assert.deepEqual([...new Set(pair.aggregations.kinds.buckets.map(bucket => bucket.ns.value))], [1]);
  assert.equal((await call(home, 'POST', '/eu:items/_search', distinct, 400)).error.cluster, 'eu');

  // An equal ID in two clusters gives two hits, in a fixed order.
  for (const [node] of places) await call(node, 'PUT', '/items/_doc/same', {n: 1000, kind: 'same', label: 'same'}, 201);
  const same = await call(home, 'POST', '/us:items,items,eu:items/_search', {query: {term: {kind: 'same'}}, sort: [{n: 'asc'}], seq_no_primary_term: true});
  assert.deepEqual(same.hits.hits.map(hit => hit._index), ['eu:items', 'items', 'us:items']);
  assert.ok(same.hits.hits.every(hit => Number.isInteger(hit._seq_no)));
  const cursor = {size: 2, query: {match_all: {}}, sort: [{n: 'desc'}, {_id: 'asc'}], search_after: [1000, 'a']};
  assert.match((await call(home, 'POST', `${all}/_search`, cursor, 400)).error.reason, /IDs can repeat/);
  const one = await call(home, 'POST', '/eu:items/_search', cursor);
  assert.deepEqual([one.hits.hits[0]._index, one.hits.hits[0]._id, one._clusters.total], ['eu:items', 'same', 1]);
  const local = await call(home, 'POST', '/items/_search', {size: 0});
  assert.equal(local._clusters, undefined);

  // Names: unknown clusters, repeats, patterns and other routes.
  assert.equal(type(await call(home, 'POST', '/asia:items/_search', {}, 404)), 'no_such_remote_cluster_exception');
  for (const [name, status] of [['items,items', 400], ['eu:items,eu:items', 400], ['eu:', 400], [':items', 404], ['eu:us:items', 400],
    ['eu:it*', 400], ['items,', 400], ['eu:..', 400], ['eu:items%2F_doc', 400]]) await call(home, 'POST', `/${name}/_search`, {}, status);
  for (const [method, path] of [['PUT', '/eu:made'], ['DELETE', '/eu:items'], ['PUT', '/eu:items/_doc/x'], ['GET', '/eu:items/_doc/d1'], ['GET', '/eu:items/_mapping'],
    ['POST', '/eu:items/_delete_by_query'], ['POST', '/eu:items/_mget'], ['POST', '/eu:items/_search?scroll=30s']])
    await call(home, method, path, method === 'GET' || method === 'DELETE' ? undefined : {}, 400);
  assert.equal((await call(eu, 'POST', '/items/_count', {})).count, 61);

  // Every cluster checks the caller's own token.
  await call(home, 'POST', `${all}/_count`, {}, 200, reader);
  const denied = await call(home, 'POST', '/items,gone:items/_search', {}, 403, reader);
  assert.equal(denied.error.cluster, 'gone');
  await call(home, 'POST', '/items,us:extra/_search', {}, 403, reader);
  await call(home, 'POST', `${all}/_search`, {}, 401, randomBytes(32).toString('hex'));
  // A missing index is an error of the whole request, and names its cluster.
  const missing = await call(home, 'POST', '/items,us:absent/_search', {}, 404);
  assert.deepEqual([type(missing), missing.error.cluster], ['index_not_found_exception', 'us']);

  // A cluster that is gone gives no partial answer. The others still work.
  await gone.stop();
  const lost = await call(home, 'POST', '/items,gone:items/_search', {}, 503);
  assert.deepEqual([type(lost), lost.error.cluster], ['remote_cluster_unavailable', 'gone']);
  assert.equal((await call(home, 'POST', `${all}/_count`, {})).count, 183);

  // The one tls-ca line also covers remotes.
  const openssl = (...args) => execFileSync('openssl', args, {cwd: root, stdio: ['ignore', 'pipe', 'pipe']});
  const fresh = ['-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:P-256', '-nodes'];
  writeFileSync(join(root, 'names'), 'subjectAltName=IP:127.0.0.1\n');
  for (const name of ['known', 'foreign']) {
    openssl('req', '-x509', ...fresh, '-days', '2', '-subj', `/CN=${name}`, '-keyout', `${name}-ca.key`, '-out', `${name}-ca.crt`);
    openssl('req', ...fresh, '-subj', '/CN=server', '-keyout', `${name}.key`, '-out', `${name}.csr`);
    openssl('x509', '-req', '-in', `${name}.csr`, '-CA', `${name}-ca.crt`, '-CAkey', `${name}-ca.key`, '-CAcreateserial', '-days', '2', '-extfile', 'names', '-out', `${name}.crt`);
    chmodSync(join(root, `${name}.key`), 0o600);
  }
  const secure = name => start(['--data', join(root, `tls-${name}`), '--auth-file', grants, '--tls-cert', join(root, `${name}.crt`), '--tls-key', join(root, `${name}.key`)]);
  const [known, foreign] = [await secure('known'), await secure('foreign')];
  const ca = readFileSync(join(root, 'known-ca.crt'));
  await new Promise((done, fail) => request({host: '127.0.0.1', port: known.port, path: '/items', method: 'PUT', ca, headers: {authorization: `Bearer ${admin}`, 'content-type': 'application/json'}},
    reply => { reply.resume(); assert.equal(reply.statusCode, 200); reply.once('end', done); }).once('error', fail).end(JSON.stringify({mappings})));
  const sealed = await router('tls.txt', ['tls-ca known-ca.crt', `shard 0 ${at(known)}`, `remote bad ${at(foreign)}`, `remote plain ${at(us)}`]);
  assert.equal((await call(sealed, 'POST', '/items/_count', {})).count, 0);
  for (const name of ['bad', 'plain']) assert.equal((await call(sealed, 'POST', `/${name}:items/_count`, {}, 503)).error.cluster, name);

  console.log('Remote search passed: 180 documents in three clusters, 30 sorted pages, 5 counts and 6 aggregations equal to one server, equal IDs, refused names, grants per cluster, a lost cluster and TLS');
} finally {
  for (const child of children) child.kill('SIGKILL');
}
