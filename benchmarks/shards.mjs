// Unix. Two shards, each a local write group of three members, behind one
// router. Checks where every document lands, merged reads against one
// unsharded server with the same documents, and what the router answers
// when a shard loses its leader or its majority under concurrent writes.
// Starts only its own processes on fresh loopback data. No existing server
// or data directory is accepted.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {chmodSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32',
  'Usage: node benchmarks/shards.mjs BINARY (Unix only)');
// Only stops a run that hangs. A busy machine needs several minutes.
const deadline = performance.now() + 900000;
function remaining(ms) {
  const available = Math.floor(deadline - performance.now());
  assert.ok(available > 0, 'overall deadline exceeded');
  return Math.min(ms, available);
}

const root = mkdtempSync(join(tmpdir(), 'rustsearch-shards-'));
const children = new Set();
process.on('exit', () => {
  for (const child of children) child.kill('SIGKILL');
  rmSync(root, {recursive: true, force: true});
});
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) {
  process.once(signal, () => {
    for (const child of children) child.kill('SIGKILL');
    process.exit(1);
  });
}
async function freePort() {
  const server = createServer();
  const port = await new Promise((done, fail) => {
    server.once('error', fail);
    server.listen(0, '127.0.0.1', () => done(server.address().port));
  });
  await new Promise(done => server.close(done));
  return port;
}

// The routing rule, written here a second time: MurmurHash3 of 32 bits with
// seed 0 over the UTF-16 little-endian ID, as a signed number modulo the
// shard count.
function murmur3(bytes) {
  let state = 0;
  const blocks = bytes.length >> 2;
  const mix = k => {
    k = Math.imul(k, 0xcc9e2d51);
    k = (k << 15) | (k >>> 17);
    return Math.imul(k, 0x1b873593);
  };
  for (let at = 0; at < blocks; at++) {
    const k = bytes[4 * at] | (bytes[4 * at + 1] << 8) | (bytes[4 * at + 2] << 16) | (bytes[4 * at + 3] << 24);
    state ^= mix(k);
    state = (state << 13) | (state >>> 19);
    state = (Math.imul(state, 5) + 0xe6546b64) | 0;
  }
  let k = 0;
  for (let at = bytes.length - 1; at >= 4 * blocks; at--) k = (k << 8) | bytes[at];
  if (bytes.length & 3) state ^= mix(k);
  state ^= bytes.length;
  state ^= state >>> 16;
  state = Math.imul(state, 0x85ebca6b);
  state ^= state >>> 13;
  state = Math.imul(state, 0xc2b2ae35);
  return (state ^ (state >>> 16)) | 0;
}
function shardOf(id, shards) {
  const bytes = [];
  for (let at = 0; at < id.length; at++) {
    const unit = id.charCodeAt(at);
    bytes.push(unit & 255, unit >> 8);
  }
  return ((murmur3(bytes) % shards) + shards) % shards;
}
// The first ID with this prefix that the rule assigns to a shard.
function idOn(shard, prefix) {
  for (let n = 0; ; n++) if (shardOf(`${prefix}-${n}`, SHARDS) === shard) return `${prefix}-${n}`;
}
assert.equal(murmur3([...Buffer.from('hello')]) >>> 0, 0x248bfa47);
assert.equal(murmur3([...Buffer.from('The quick brown fox jumps over the lazy dog')]) >>> 0, 0x2e4ff723);

function launch(node, args, greeting) {
  const child = spawn(resolve(binary), args, {stdio: ['ignore', 'pipe', 'pipe']});
  children.add(child);
  node.child = child;
  node.stderr = '';
  node.stopped = new Promise(done => child.once('close', () => {
    children.delete(child);
    if (node.child === child) node.child = null;
    done();
  }));
  child.stderr.setEncoding('utf8').on('data', text => { node.stderr = (node.stderr + text).slice(-2000); });
  const lines = createInterface({input: child.stdout});
  return Promise.race([lines[Symbol.asyncIterator]().next().then(line => line.value), node.stopped, delay(remaining(30000))])
    .then(line => {
      lines.close();
      assert.match(line ?? '', greeting, `process did not start: ${node.stderr}`);
    });
}
async function kill(node) {
  if (!node.child) return;
  node.child.kill('SIGKILL');
  await node.stopped;
}

let requests = 0;
async function call(node, method, path, body, raw) {
  requests++;
  // Outside the try, so that the overall deadline ends the run instead of
  // looking like a member that does not answer.
  const limit = remaining(45000);
  try {
    const response = await fetch(`http://127.0.0.1:${node.http}${path}`, {
      method, body: body === undefined ? undefined : raw ? body : JSON.stringify(body), redirect: 'error',
      signal: AbortSignal.timeout(limit),
      headers: {'content-type': raw ? 'application/x-ndjson' : 'application/json',
        ...(node.token ? {authorization: `Bearer ${node.token}`} : {})}
    });
    const text = await response.text();
    return {status: response.status, text, body: text ? JSON.parse(text) : null};
  } catch (error) {
    return {status: 0, body: null};
  }
}
const kind = reply => reply.body?.error?.type;

const SHARDS = 2;
// Every member of every shard loads the same fresh grants. They exist only
// in this run. The router holds none and passes the caller's header on.
const tokens = {admin: randomBytes(32).toString('hex'), reader: randomBytes(32).toString('hex')};
const grants = join(root, 'tokens');
writeFileSync(grants, `${tokens.admin} admin\n${tokens.reader} read:items\n`, {mode: 0o600});
chmodSync(grants, 0o600);
const groups = [];
async function member(shard, id) {
  return {shard, id, token: tokens.admin, http: await freePort(), peer: await freePort(), dir: join(root, `shard-${shard}-data-${id}`),
    file: join(root, `shard-${shard}-member-${id}.json`), child: null, stopped: null, stderr: ''};
}
function configure(node, members) {
  writeFileSync(node.file, JSON.stringify({
    // Every shard is a group of its own, with its own identity and secret.
    group: `5ca1ab1e5ca1ab1e5ca1ab1e5ca1ab0${node.shard}`, id: node.id, retain: 64,
    secret: `disposable shard ${node.shard} probe secret, never reused`,
    members: members.map(other => ({id: other.id, peer: `127.0.0.1:${other.peer}`, http: `127.0.0.1:${other.http}`}))
  }), {mode: 0o600});
  chmodSync(node.file, 0o600);
}
// While a member is down, another process can take its port for a moment.
// Only that is tried again. Every other failure to start ends the run.
async function startMember(node) {
  for (let tries = 0; ; tries++) {
    try {
      return await launch(node,
        ['--data', node.dir, '--bind', `127.0.0.1:${node.http}`, '--cluster', node.file, '--auth-file', grants], /^RustSearch listening on /);
    } catch (error) {
      if (tries === 60 || !error.message.includes('AddrInUse')) throw error;
      await node.stopped;
      await delay(remaining(500));
    }
  }
}
const status = async node => (await call(node, 'GET', '/_rustsearch/replication')).body;
async function leader(members, label, rest = true) {
  const until = performance.now() + remaining(60000);
  for (;;) {
    const states = await Promise.all(members.map(status));
    const leaders = states.filter(state => state?.role === 'leader');
    if (leaders.length === 1 && states.every(state => state && state.error === false && state.leader === states[0].leader
      && (!rest || (state.applied === state.last && state.last === leaders[0].last)))) {
      return members[states.findIndex(state => state.role === 'leader')];
    }
    assert.ok(performance.now() < until, `${label}: members did not converge ${JSON.stringify(states)}`);
    await delay(100);
  }
}

const mappings = {properties: {n: {type: 'long'}, label: {type: 'text'}, kind: {type: 'keyword'}, price: {type: 'double'}, at: {type: 'date'}, band: {type: 'long'}, family: {type: 'keyword'},
  parts: {type: 'nested', properties: {tag: {type: 'keyword'}, size: {type: 'long'}}}}};
const words = ['printer', 'scanner', 'offline', 'paper', 'toner', 'network', 'cable', 'driver'];
const source = n => ({n, label: `${words[n % words.length]} ${words[(n * 7 + 3) % words.length]} unit`,
  kind: ['a', 'b', 'c'][n % 3], ...(n % 5 === 0 ? {} : {price: (n % 40) / 4 - 3}),
  ...(n % 6 === 0 ? {} : {band: n % 11 - 5}),
  // Families occur on both shards. Some rows have none, or several with a repeat.
  ...(n % 8 === 0 ? {} : {family: n % 9 === 0 ? [`f${n % 13}`, `f${n % 17}`, `f${n % 13}`] : `f${n % 13}`}),
  ...(n % 4 === 0 ? {} : {parts: Array.from({length: n % 4}, (_, i) => ({tag: i === 1 ? ['t1', `t${n % 9}`, 't1'] : `t${(n + i) % 9}`, size: n + i}))}),
  ...(n % 7 === 0 ? {} : {at: new Date(Date.UTC(2026, 0, 1) + (n % 90) * 3600000 * 7 - (n % 2) * 86400000 * 400).toISOString()})});

// Everything one member holds, with revisions.
async function contents(node) {
  const found = new Map();
  let after;
  for (;;) {
    const page = await call(node, 'POST', '/items/_search', {size: 250, query: {match_all: {}}, sort: [{n: 'asc'}, {_id: 'asc'}],
      ...(after ? {search_after: after} : {})});
    assert.equal(page.status, 200, JSON.stringify(page));
    if (page.body.hits.hits.length === 0) return found;
    after = page.body.hits.hits.at(-1).sort;
    const {docs} = (await call(node, 'POST', '/items/_mget', {ids: page.body.hits.hits.map(hit => hit._id)})).body;
    for (const doc of docs) found.set(doc._id, {source: doc._source, version: doc._version, seq: doc._seq_no, term: doc._primary_term});
  }
}
// Every member of every shard holds exactly the IDs the rule assigns to its
// shard, and the members of one shard hold the same revisions.
async function placement(label) {
  const all = new Map();
  for (const [shard, members] of groups.entries()) {
    const up = members.filter(node => node.child);
    await leader(up, `${label}: shard ${shard}`);
    const copies = [];
    for (const node of up) copies.push(await contents(node));
    for (const copy of copies) assert.deepEqual([...copy].sort(), [...copies[0]].sort(), `${label}: members of shard ${shard} differ`);
    for (const [id, stored] of copies[0]) {
      assert.equal(shardOf(id, SHARDS), shard, `${label}: ${id} is on shard ${shard}`);
      assert.ok(!all.has(id), `${label}: ${id} is on two shards`);
      all.set(id, stored);
    }
  }
  return all;
}

try {
  for (let shard = 0; shard < SHARDS; shard++) {
    const members = [await member(shard, 1), await member(shard, 2), await member(shard, 3)];
    for (const node of members) configure(node, members);
    groups.push(members);
  }
  await Promise.all(groups.flat().map(startMember));
  for (const [shard, members] of groups.entries()) await leader(members, `start of shard ${shard}`);

  const routeFile = join(root, 'route.txt');
  writeFileSync(routeFile, `# disposable probe\n${groups.map((members, shard) =>
    `shard ${shard} ${members.map(node => `127.0.0.1:${node.http}`).join(' ')}`).join('\n')}\n`);
  const router = {http: await freePort(), child: null, token: tokens.admin};
  await launch(router, ['--route', routeFile, '--bind', `127.0.0.1:${router.http}`], /^RustSearch router listening on /);
  const single = {http: await freePort(), child: null};
  await launch(single, ['--data', join(root, 'single'), '--bind', `127.0.0.1:${single.http}`], /^RustSearch listening on /);

  // The router only starts as a router, on a checked file.
  for (const [text, args] of [
    ['shard 0 192.0.2.1:9200\n', []], ['shard 1 127.0.0.1:19201\n', []], ['', []],
    [`shard 0 127.0.0.1:${groups[0][0].http}\n`, ['--data', join(root, 'never')]],
  ]) {
    const file = join(root, 'bad-route.txt');
    writeFileSync(file, text);
    const child = spawn(resolve(binary), ['--route', file, '--bind', `127.0.0.1:${await freePort()}`, ...args], {stdio: 'ignore'});
    children.add(child);
    const code = await new Promise(done => child.once('close', done));
    children.delete(child);
    assert.notEqual(code, 0, `a router started on ${JSON.stringify(text)} ${args}`);
  }

  const identity = await call(router, 'GET', '/');
  assert.deepEqual(identity.body.shards, [{shard: 0, members: 3}, {shard: 1, members: 3}]);
  assert.equal((await call(router, 'GET', '/items/_mapping')).status, 404);
  assert.equal((await call(router, 'POST', '/items/_count', {})).status, 404);

  // One index, created on every shard.
  assert.deepEqual((await call(router, 'PUT', '/items', {mappings})).body, {acknowledged: true, shards_acknowledged: true, index: 'items'});
  assert.equal((await call(single, 'PUT', '/items', {mappings})).status, 200);
  for (const members of groups) {
    const lead = await leader(members, 'after creation');
    assert.deepEqual((await call(lead, 'GET', '/items/_mapping')).body, (await call(router, 'GET', '/items/_mapping')).body);
  }
  const again = await call(router, 'PUT', '/items', {mappings});
  assert.equal(again.status, 400);
  assert.equal(kind(again), 'resource_already_exists_exception');
  assert.equal((await call(router, 'HEAD', '/items')).status, 200);
  assert.equal((await call(router, 'HEAD', '/absent')).status, 404);

  // Documents by every write route. The same documents go to the single
  // server, which stands for the unsharded answer.
  const model = new Map();
  const both = async (method, path, body, expected) => {
    let sharded = await call(router, method, path, body);
    // A busy machine can miss an election or confirm an entry late. These
    // answers say that nothing was applied.
    for (let tries = 0; tries < 20 && sharded.status === 503 && ['shard_unavailable', 'cluster_write_pending'].includes(kind(sharded)); tries++) {
      await delay(250);
      sharded = await call(router, method, path, body);
    }
    const plain = await call(single, method, path, body);
    assert.equal(sharded.status, expected, `${method} ${path}: ${JSON.stringify(sharded)}`);
    assert.equal(plain.status, expected, `${method} ${path} on the single server: ${JSON.stringify(plain)}`);
    return sharded;
  };
  const ids = ['plain', 'with space', 'sl/ash', 'caf\u00e9', '\u20ac-euro', 'grin-\ud83d\ude00', 'q?x=1&y', '%41', 'a+b', '#hash'];
  for (const [n, id] of ids.entries()) {
    const reply = await both('PUT', `/items/_doc/${encodeURIComponent(id)}`, source(n), 201);
    assert.equal(reply.body._id, id);
    model.set(id, source(n));
  }
  assert.ok(new Set(ids.map(id => shardOf(id, SHARDS))).size === SHARDS, 'the special IDs cover both shards');
  for (let n = 10; n < 40; n++) {
    const id = `single-${n}`;
    const route = ['_doc', '_create'][n % 2];
    await both(n % 4 === 0 ? 'POST' : 'PUT', `/items/${route}/${id}`, source(n), 201);
    model.set(id, source(n));
  }
  assert.equal((await both('PUT', '/items/_create/single-10', source(1), 409)).body.error.type, 'version_conflict_engine_exception');
  // A partial update, an upsert, a guarded write and a delete each reach
  // the shard of their ID.
  await both('POST', '/items/_update/single-11', {doc: {kind: 'z'}}, 200);
  model.set('single-11', {...source(11), kind: 'z'});
  await both('POST', '/items/_update/upserted', {doc: source(41), doc_as_upsert: true}, 201);
  model.set('upserted', source(41));
  const seen = await call(router, 'GET', '/items/_doc/single-12');
  assert.equal(seen.status, 200);
  const guarded = await call(router, 'PUT',
    `/items/_doc/single-12?if_seq_no=${seen.body._seq_no}&if_primary_term=${seen.body._primary_term}`, source(42));
  assert.equal(guarded.status, 200, JSON.stringify(guarded));
  assert.equal((await call(router, 'PUT',
    `/items/_doc/single-12?if_seq_no=${seen.body._seq_no}&if_primary_term=${seen.body._primary_term}`, source(43))).status, 409);
  assert.equal((await call(single, 'PUT', '/items/_doc/single-12', source(42))).status, 200);
  model.set('single-12', source(42));
  await both('DELETE', '/items/_doc/single-13', undefined, 200);
  model.delete('single-13');
  await both('DELETE', '/items/_doc/single-13', undefined, 404);
  assert.deepEqual((await call(router, 'GET', '/items/_source/single-11')).body, model.get('single-11'));
  assert.equal((await call(router, 'GET', '/items/_source/absent')).status, 404);

  // Without an ID the router chooses one and the shard with it.
  const chosen = new Set();
  for (let n = 50; n < 70; n++) {
    const reply = await call(router, 'POST', '/items/_doc', source(n));
    assert.equal(reply.status, 201, JSON.stringify(reply));
    assert.match(reply.body._id, /^[A-Za-z0-9_-]{16,}$/);
    chosen.add(reply.body._id);
    model.set(reply.body._id, source(n));
    assert.equal((await call(single, 'PUT', `/items/_doc/${reply.body._id}`, source(n))).status, 201);
  }
  assert.equal(chosen.size, 20);
  assert.equal(new Set([...chosen].map(id => shardOf(id, SHARDS))).size, SHARDS, 'chosen IDs reach both shards');

  // A bulk request is split by shard and answered in request order.
  const lines = [];
  const expected = [];
  for (let n = 100; n < 400; n++) {
    const id = `bulk-${n}`;
    lines.push(JSON.stringify({[n % 2 ? 'index' : 'create']: {_id: id}}), JSON.stringify(source(n)));
    expected.push([n % 2 ? 'index' : 'create', id, 201]);
    model.set(id, source(n));
  }
  lines.push(JSON.stringify({delete: {_id: 'single-14'}}));
  expected.push(['delete', 'single-14', 200]);
  model.delete('single-14');
  lines.push(JSON.stringify({update: {_id: 'single-15'}}), JSON.stringify({doc: {kind: 'y'}}));
  expected.push(['update', 'single-15', 200]);
  model.set('single-15', {...source(15), kind: 'y'});
  lines.push(JSON.stringify({create: {_id: 'single-16'}}), JSON.stringify(source(1)));
  expected.push(['create', 'single-16', 409]);
  lines.push(JSON.stringify({update: {_id: 'never-there'}}), JSON.stringify({doc: {kind: 'y'}}));
  expected.push(['update', 'never-there', 404]);
  const ndjson = `${lines.join('\n')}\n`;
  const bulked = await call(router, 'POST', '/items/_bulk', ndjson, true);
  assert.equal(bulked.status, 200, JSON.stringify(bulked).slice(0, 400));
  assert.equal(bulked.body.errors, true);
  assert.deepEqual(bulked.body.items.map(item => {
    const [[op, row]] = Object.entries(item);
    return [op, row._id, row.status];
  }), expected);
  const plainBulk = await call(single, 'POST', '/items/_bulk', ndjson, true);
  assert.deepEqual(plainBulk.body.items.map(item => Object.values(item)[0].status), expected.map(row => row[2]));
  for (const [text, reason] of [
    [`${JSON.stringify({index: {}})}\n${JSON.stringify(source(1))}\n`, /requires an _id/],
    [`${JSON.stringify({index: {_id: 'x'}})}\n${JSON.stringify(source(1))}\n${JSON.stringify({delete: {_id: 'x'}})}\n`, /duplicate id/],
    [`${JSON.stringify({index: {_id: 'x', _index: 'other'}})}\n${JSON.stringify(source(1))}\n`, /different target index/],
    [`${JSON.stringify({index: {_id: 'x'}})}\n`, /missing source/],
    ['', /empty bulk/],
  ]) {
    const refused = await call(router, 'POST', '/items/_bulk', text, true);
    assert.equal(refused.status, 400, text);
    assert.match(refused.body.error.reason, reason);
  }
  // A refusal that every asked shard gives alike arrives as the member gave it.
  const wrong = `${JSON.stringify({index: {_id: idOn(0, 'bad')}})}\n{"n":"not a number"}\n${JSON.stringify({index: {_id: idOn(1, 'bad')}})}\n{"n":"not a number"}\n`;
  const strict = await call(router, 'POST', '/items/_bulk', wrong, true);
  const strictPlain = await call(single, 'POST', '/items/_bulk', wrong, true);
  assert.equal(strict.status, strictPlain.status);
  assert.deepEqual(strict.body.error ?? strict.body.items.map(item => Object.values(item)[0].status),
    strictPlain.body.error ?? strictPlain.body.items.map(item => Object.values(item)[0].status));

  assert.equal((await call(router, 'POST', '/items/_refresh')).status, 200);
  assert.equal((await call(single, 'POST', '/items/_refresh')).status, 200);
  let stored = await placement('after loading');
  assert.deepEqual([...stored.keys()].sort(), [...model.keys()].sort());
  for (const [id, entry] of stored) assert.deepEqual(entry.source, model.get(id), id);
  const perShard = [0, 1].map(shard => [...model.keys()].filter(id => shardOf(id, SHARDS) === shard).length);
  assert.ok(perShard.every(count => count > model.size / 4), `uneven shards ${perShard}`);

  // Merged reads equal the unsharded answer.
  const queries = [
    {match_all: {}}, {term: {kind: 'a'}}, {range: {n: {gte: 120, lt: 260}}}, {match: {label: 'printer'}},
    {bool: {filter: [{term: {kind: 'b'}}], must_not: [{range: {n: {lt: 150}}}]}}, {exists: {field: 'price'}},
    {term: {kind: 'nothing'}},
  ];
  let pages = 0;
  for (const query of queries) {
    const counted = await both('POST', '/items/_count', {query}, 200);
    const plainCount = (await call(single, 'POST', '/items/_count', {query})).body.count;
    assert.equal(counted.body.count, plainCount, JSON.stringify(query));
    assert.deepEqual(counted.body._shards, {total: 2, successful: 2, failed: 0});
    // Members break ties by ascending ID, and so does the router.
    for (const sort of [[{n: 'asc'}], [{n: 'desc'}], 'n', [{n: {order: 'desc'}}, {_id: 'asc'}], [{price: 'asc'}], [{price: 'desc'}],
      [{kind: 'asc'}], [{kind: 'desc'}], [{at: 'asc'}], [{at: 'desc'}]]) {
      for (const [from, size] of [[0, 10], [7, 25], [0, 500], [330, 40]]) {
        // A member pages a sort with an ID key only from the start.
        if (from > 0 && sort.length === 2) continue;
        const body = {query, sort, from, size, _source: false};
        const sharded = await call(router, 'POST', '/items/_search', body);
        const plain = await call(single, 'POST', '/items/_search', body);
        assert.equal(sharded.status, 200, JSON.stringify(sharded).slice(0, 300));
        assert.deepEqual(sharded.body.hits.total, plain.body.hits.total);
        assert.deepEqual(sharded.body.hits.hits.map(hit => [hit._id, hit.sort[0]]),
          plain.body.hits.hits.map(hit => [hit._id, hit.sort[0]]), JSON.stringify(body));
        pages++;
      }
    }
    // By score: each shard scores with its own statistics, so the order may
    // differ from one index. The set of matches may not.
    const scored = await call(router, 'POST', '/items/_search', {query, size: 1000});
    const plainScored = await call(single, 'POST', '/items/_search', {query, size: 1000});
    assert.deepEqual(scored.body.hits.hits.map(hit => hit._id).sort(), plainScored.body.hits.hits.map(hit => hit._id).sort());
    for (const hit of scored.body.hits.hits) assert.deepEqual(hit._source, model.get(hit._id));
    const scores = scored.body.hits.hits.map(hit => hit._score);
    assert.deepEqual(scores, [...scores].sort((a, b) => b - a), 'merged scores descend');
  }
  // A cursor walks the whole index in the unsharded order. Many documents
  // share a band and some have none, so pages end inside ties.
  let walked = 0;
  for (const direction of ['asc', 'desc']) {
    for (const size of [1, 37, 250]) {
      const query = size === 1 ? {term: {band: 3}} : {match_all: {}};
      const walk = async node => {
        const found = [];
        for (let after; ;) {
          const page = await call(node, 'POST', '/items/_search', {query, size, _source: false, sort: [{band: direction}, {_id: 'asc'}],
            ...(after ? {search_after: after} : {})});
          assert.equal(page.status, 200, page.text?.slice(0, 300));
          if (page.body.hits.hits.length === 0) return found;
          found.push(...page.body.hits.hits.map(hit => [hit._id, hit.sort, page.body.hits.total.value]));
          // The text of the key, because a missing value is the largest or
          // smallest 64-bit integer.
          after = [JSON.rawJSON(/"sort":\[(-?\d+),[^\[]*$/.exec(page.text)[1]), page.body.hits.hits.at(-1).sort[1]];
        }
      };
      const [sharded, plain] = [await walk(router), await walk(single)];
      assert.ok(plain.length > 20);
      assert.deepEqual(sharded, plain, `cursor ${direction} in pages of ${size}`);
      walked += sharded.length;
    }
  }

  // A point in time over both shards keeps the order and the documents of
  // its opening while documents are added, changed and removed.
  const keyOrder = direction => [{band: direction}, {_id: 'asc'}];
  const openView = async (node, seconds = 60) => call(node, 'POST', `/items/_search/point_in_time?keep_alive=${seconds}s`);
  const closeView = (node, id) => call(node, 'DELETE', '/_search/point_in_time', {pit_id: [id]});
  const viewSort = () => ({sort: keyOrder('asc')});
  const viewPage = (node, id, body) => call(node, 'POST', '/_search', {pit: {id}, ...body});
  const latest = async (node, direction) => (await call(node, 'POST', '/items/_search',
    {query: {match_all: {}}, size: 1000, sort: keyOrder(direction)})).body.hits;
  const frozen = {asc: await latest(single, 'asc'), desc: await latest(single, 'desc')};
  const opened = await openView(router);
  assert.equal(opened.status, 200, JSON.stringify(opened));
  assert.deepEqual(opened.body._shards, {total: 2, successful: 2, failed: 0});
  assert.ok(Math.abs(opened.body.creation_time - Date.now()) < 60000);
  const view = opened.body.pit_id;
  const touched = [idOn(0, 'view'), idOn(1, 'view')];
  for (const id of touched) await both('PUT', `/items/_doc/${id}`, source(77), 201);
  const victims = [0, 1].map(shard => [...model.keys()].find(id => id.startsWith('bulk-') && shardOf(id, SHARDS) === shard && model.get(id).band !== undefined));
  await both('DELETE', `/items/_doc/${victims[0]}`, undefined, 200);
  await both('PUT', `/items/_doc/${victims[1]}`, {...model.get(victims[1]), band: 99}, 200);
  await both('POST', '/items/_refresh', undefined, 200);
  let viewed = 0;
  for (const [direction, size] of [['asc', 41], ['desc', 150]]) {
    const found = [];
    for (let after; ;) {
      const page = await viewPage(router, view, {size, query: {match_all: {}}, sort: keyOrder(direction), ...(after ? {search_after: after} : {})});
      assert.equal(page.status, 200, page.text?.slice(0, 300));
      assert.equal(page.body.pit_id, view);
      assert.deepEqual(page.body.hits.total, frozen[direction].total);
      if (page.body.hits.hits.length === 0) break;
      assert.ok(page.body.hits.hits.length <= size);
      found.push(...page.body.hits.hits.map(hit => [hit._id, hit.sort, hit._source]));
      after = [JSON.rawJSON(/"sort":\[(-?\d+),"[^\[]*$/.exec(page.text)[1]), page.body.hits.hits.at(-1).sort[1]];
    }
    assert.deepEqual(found, frozen[direction].hits.map(hit => [hit._id, hit.sort, hit._source]), `point in time ${direction}`);
    viewed += found.length;
    assert.notDeepEqual((await latest(router, direction)).hits.map(hit => hit._id), found.map(row => row[0]), 'the live index moved on');
  }
  // A scroll does the same with an ID that carries its position.
  const readScroll = async (size, direction) => {
    const found = [];
    let page = await call(router, 'POST', '/items/_search?scroll=30s', {size, sort: keyOrder(direction)});
    for (;;) {
      assert.equal(page.status, 200, page.text?.slice(0, 300));
      const current = page.body._scroll_id;
      if (page.body.hits.hits.length === 0) {
        assert.deepEqual((await call(router, 'DELETE', '/_search/scroll', {scroll_id: [current]})).body, {succeeded: true, num_freed: 1});
        assert.equal((await call(router, 'POST', '/_search/scroll', {scroll_id: current})).status, 404);
        return found;
      }
      assert.equal(page.body.hits.total.value, model.size + 1);
      found.push(...page.body.hits.hits.map(hit => [hit._id, hit.sort, hit._source]));
      const next = await call(router, 'POST', '/_search/scroll', {scroll_id: current, scroll: '30s'});
      // The same ID gives the same page again.
      if (found.length === size) {
        const repeated = await call(router, 'POST', '/_search/scroll', {scroll_id: current});
        assert.deepEqual([repeated.body.hits, repeated.body._scroll_id], [next.body.hits, next.body._scroll_id]);
      }
      page = next;
    }
  };
  for (const [direction, size] of [['asc', 90], ['desc', 1000]]) {
    const now = (await latest(single, direction)).hits.map(hit => [hit._id, hit.sort, hit._source]);
    assert.deepEqual(await readScroll(size, direction), now, `scroll ${direction}`);
    viewed += now.length;
  }
  for (const [path, body, code] of [['/items/_search?scroll=61s', viewSort(), 400], ['/items/_search?scroll=30s&x=1', viewSort(), 400],
    ['/items/_search?scroll=30s', {}, 400], ['/items/_search?scroll=30s', {...viewSort(), size: 1001}, 400], ['/items/_search?scroll=30s', {...viewSort(), size: 0}, 400],
    ['/items/_search?scroll=30s', {...viewSort(), from: 1}, 400], ['/items/_search?scroll=30s', {...viewSort(), query: {term: {kind: 'a'}}}, 400],
    ['/items/_search?scroll=30s', {sort: [{kind: 'asc'}, {_id: 'asc'}]}, 400], ['/items/_search?scroll=30s', {sort: [{kind: 'asc'}, {_id: 'asc'}]}, 400],
    ['/items/_search?scroll=30s', {sort: [{kind: 'asc'}, {_id: 'asc'}]}, 400], ['/absent/_search?scroll=30s', viewSort(), 404],
    ['/_search/scroll', {}, 400], ['/_search/scroll', {scroll_id: 'rss1.00'}, 404], ['/_search/scroll', {scroll_id: view}, 404], ['/_search/scroll?scroll=30s', {scroll_id: 'x'}, 400]]) {
    const reply = await call(router, 'POST', path, body);
    assert.equal(reply.status, code, `${path} ${JSON.stringify(body)}: ${JSON.stringify(reply)}`);
  }
  assert.equal((await call({http: router.http, token: tokens.reader}, 'POST', '/items/_search?scroll=30s', viewSort())).status, 403);
  // The ID is bound to the opening grant and to the members it names.
  const viewBody = {sort: keyOrder('asc')};
  assert.equal((await viewPage({http: router.http}, view, viewBody)).status, 401);
  assert.equal((await viewPage({http: router.http, token: tokens.reader}, view, viewBody)).status, 403);
  assert.equal((await openView({http: router.http, token: tokens.reader})).status, 403);
  for (const id of ['', 'x', 'rsp1', view.replace('rsp1', 'rsp2'), `${view}.0:a`, view.replace(/\.\d:/, '.7:'), view.slice(0, -1)]) {
    const reply = await viewPage(router, id, viewBody);
    assert.deepEqual([reply.status, kind(reply)], [404, 'resource_not_found_exception'], id);
  }
  for (const body of [{}, {sort: [{band: 'asc'}]}, {sort: keyOrder('asc'), from: 1}, {sort: keyOrder('asc'), query: {term: {kind: 'a'}}},
    {sort: keyOrder('asc'), aggs: {}}, {sort: keyOrder('asc'), size: -1}]) {
    assert.equal((await viewPage(router, view, body)).status, 400, JSON.stringify(body));
  }
  assert.equal((await call(router, 'POST', '/_search', {query: {match_all: {}}})).status, 400);
  for (const path of ['/items/_search/point_in_time', '/items/_search/point_in_time?keep_alive=61s', '/items/_search/point_in_time?keep_alive=30s&x=1']) {
    assert.equal((await call(router, 'POST', path)).status, 400, path);
  }
  assert.equal((await call(router, 'POST', '/absent/_search/point_in_time?keep_alive=30s')).status, 404);
  assert.deepEqual((await closeView(router, view)).body, {pits: [{successful: true, pit_id: view}]});
  assert.equal((await viewPage(router, view, viewBody)).status, 404);
  assert.equal((await closeView(router, view)).status, 404);

  // With one shard full, the shard that had room is released again. A
  // member holds two views per index, so a leak would fill it.
  const direct = [];
  for (const node of groups[1]) for (let n = 0; n < 2; n++) {
    const reply = await openView(node);
    assert.equal(reply.status, 200, JSON.stringify(reply));
    direct.push([node, reply.body.pit_id]);
  }
  for (let n = 0; n < 3; n++) {
    const full = await openView(router);
    assert.equal(full.status, 429, JSON.stringify(full));
  }
  for (const [node, id] of direct) assert.equal((await closeView(node, id)).status, 200);
  const pair = [await openView(router), await openView(router)];
  assert.deepEqual(pair.map(reply => reply.status), [200, 200], JSON.stringify(pair));
  assert.equal((await closeView(router, pair[0].body.pit_id)).status, 200);
  // Without the member that holds it, a part of the view is gone. No other
  // member can stand in, and the answer is never half of the documents.
  const holder = groups[0][Number(/^rsp1\.(\d):/.exec(pair[1].body.pit_id)[1])];
  await kill(holder);
  const without = await viewPage(router, pair[1].body.pit_id, viewBody);
  assert.deepEqual([without.status, kind(without)], [503, 'shard_unavailable']);
  await startMember(holder);
  assert.equal((await viewPage(router, pair[1].body.pit_id, viewBody)).status, 404);
  assert.equal((await closeView(router, pair[1].body.pit_id)).status, 404);
  await leader(groups[0], 'after the holder of a view returned');
  for (const id of touched) await both('DELETE', `/items/_doc/${id}`, undefined, 200);
  await both('PUT', `/items/_doc/${victims[0]}`, model.get(victims[0]), 201);
  await both('PUT', `/items/_doc/${victims[1]}`, model.get(victims[1]), 200);
  await both('POST', '/items/_refresh', undefined, 200);

  // Aggregations equal the unsharded answer. Sums of price are multiples of
  // a quarter, so the order of adding cannot change them.
  const metrics = field => Object.fromEntries(['min', 'max', 'sum', 'avg', 'stats', 'value_count'].map(type => [`${type}_${field}`, {[type]: {field}}]));
  const buckets = {
    kinds: {terms: {field: 'kind'}}, top: {terms: {field: 'kind', size: 2}}, one: {terms: {field: 'kind', size: 1}},
    steps: {histogram: {field: 'n', interval: 7, min_doc_count: 1}}, full: {histogram: {field: 'n', interval: 25, min_doc_count: 25}},
    prices: {histogram: {field: 'price', interval: 0.5, min_doc_count: 3}},
    weeks: {date_histogram: {field: 'at', calendar_interval: 'week', min_doc_count: 1}},
    months: {date_histogram: {field: 'at', calendar_interval: 'month', time_zone: '+02:00', min_doc_count: 2}},
    days: {date_histogram: {field: 'at', calendar_interval: 'day', time_zone: 'Europe/Amsterdam', min_doc_count: 1}},
    families: {terms: {field: 'kind', size: 3}, aggs: {models: {cardinality: {field: 'family'}}}},
    again: {terms: {field: 'family', size: 6}, aggregations: {same: {cardinality: {field: 'family'}}}},
    onlyA: {filter: {term: {kind: 'a'}}, aggs: {...metrics('price'), low: {min: {field: 'n'}}}},
    none: {filter: {term: {kind: 'nothing'}}, aggs: {mean: {avg: {field: 'n'}}, all: {stats: {field: 'price'}}}},
  };
  // Empty buckets, also those between the ranges of two shards.
  const filled = {
    gaps: {histogram: {field: 'n', interval: 1.7}}, wide: {histogram: {field: 'price', interval: 0.3, extended_bounds: {min: -3, max: 90}}},
    hours: {date_histogram: {field: 'at', fixed_interval: '36h', time_zone: '-03:30'}},
    quarters: {date_histogram: {field: 'at', calendar_interval: 'quarter', min_doc_count: 0}},
    allDays: {date_histogram: {field: 'at', calendar_interval: 'day', time_zone: 'Europe/Amsterdam'}},
  };
  // The order is applied after the numbers of all shards are added.
  const grouped = {
    means: {terms: {field: 'family', size: 4, order: {mean: 'desc'}}, aggs: {mean: {avg: {field: 'price'}}, all: {stats: {field: 'n'}}}},
    lows: {terms: {field: 'family', size: 5, order: {'all.min': 'asc'}}, aggs: {all: {stats: {field: 'price'}}}},
    names: {terms: {field: 'family', size: 3, order: {_key: 'desc'}}}, rare: {terms: {field: 'kind', order: {_count: 'asc'}, size: 1}},
    plain: {terms: {field: 'kind'}, aggs: metrics('price')},
  };
  const measured = {
    steps: {histogram: {field: 'n', interval: 1.7}, aggs: metrics('price')},
    busy: {histogram: {field: 'price', interval: 0.5, min_doc_count: 3}, aggs: {total: {sum: {field: 'n'}}}},
    months: {date_histogram: {field: 'at', calendar_interval: 'month', time_zone: '+02:00'}, aggs: {total: {sum: {field: 'price'}}, all: {stats: {field: 'n'}}}},
    summary: {max_bucket: {buckets_path: 'months>_count'}},
  };
  const selected = {
    families: {cardinality: {field: 'family'}}, numbers: {cardinality: {field: 'n'}},
    perKind: {terms: {field: 'kind', order: {models: 'desc'}}, aggs: {models: {cardinality: {field: 'family'}}, mean: {avg: {field: 'price'}}}},
    monthly: {date_histogram: {field: 'at', calendar_interval: 'month'}, aggs: {models: {cardinality: {field: 'family'}}}},
    halves: {date_range: {field: 'at', ranges: [{to: '2026-03-01'}, {from: '2026-03-01', to: '2026-05-01'}, {key: 'late', from: '2026-05-01'}]}, aggs: {models: {cardinality: {field: 'family'}}, total: {sum: {field: 'n'}}}},
    lone: {terms: {field: 'kind'}, aggs: {numbers: {cardinality: {field: 'n'}}}},
    without: {missing: {field: 'price'}, aggs: {models: {cardinality: {field: 'family'}}}},
    split: {filters: {filters: {cheap: {range: {price: {lt: 10}}}, notA: {bool: {must_not: [{term: {kind: 'a'}}]}}}}, aggs: {total: {sum: {field: 'n'}}, models: {cardinality: {field: 'family'}}}},
    low: {filter: {range: {n: {lt: 50}}}, aggs: {models: {cardinality: {field: 'family'}}}},
    bands: {range: {field: 'price', ranges: [{from: 10}, {to: 10}, {from: 5, to: 20.25}, {key: 'none', from: 1e6}]}, aggs: {total: {sum: {field: 'n'}}, mean: {avg: {field: 'price'}}}},
  };
  // Calculations over the counts of whole buckets, not of one shard's part.
  const over = (source, types) => Object.fromEntries(types.map(type => [`${source}_${type}`, {[type]: {buckets_path: `${source}>_count`}}]));
  const five = ['sum_bucket', 'avg_bucket', 'stats_bucket', 'min_bucket', 'max_bucket'];
  const pipelines = {
    gaps: {histogram: {field: 'n', interval: 1.7}, aggs: {running: {cumulative_sum: {buckets_path: '_count'}}, change: {derivative: {buckets_path: '_count'}}}},
    ...over('gaps', five), days: buckets.days, ...over('days', five),
    full: {...buckets.full}, ...over('full', ['stats_bucket', 'max_bucket']),
  };
  let groupings = 0;
  for (const query of queries) {
    for (const aggs of [buckets, filled, pipelines, grouped, measured, selected, {...metrics('n'), ...metrics('price')}]) {
      for (const [key, size] of [['aggs', 0], ['aggregations', 5]]) {
        const body = {query, size, sort: 'n', [key]: aggs, ...(size ? {post_filter: {term: {kind: 'a'}}} : {})};
        const sharded = await both('POST', '/items/_search', body, 200);
        const plain = await call(single, 'POST', '/items/_search', body);
        assert.deepEqual(sharded.body.aggregations, plain.body.aggregations, JSON.stringify(query));
        assert.deepEqual([sharded.body.hits.total, sharded.body.hits.hits.map(hit => hit._id)], [plain.body.hits.total, plain.body.hits.hits.map(hit => hit._id)]);
        groupings += Object.keys(aggs).length;
      }
    }
  }
  // Every key once, page by page, and the objects inside the documents.
  let keyPages = 0;
  for (const query of queries) {
    for (const size of [3, 1000]) {
      for (let after, seen = new Set();; keyPages++) {
        const body = {query, size: 0, aggs: {keys: {composite: {size, sources: [{name: {terms: {field: 'family'}}}], ...(after ? {after} : {})}}}};
        const {keys} = (await both('POST', '/items/_search', body, 200)).body.aggregations;
        assert.deepEqual(keys, (await call(single, 'POST', '/items/_search', body)).body.aggregations.keys, JSON.stringify(body));
        for (const bucket of keys.buckets) {
          assert.ok(!seen.has(bucket.key.name));
          seen.add(bucket.key.name);
        }
        if (!keys.buckets.length) break;
        after = keys.after_key;
      }
    }
    for (const inner of [{}, {aggs: {tags: {terms: {field: 'parts.tag', size: 4}}}}]) {
      const body = {query, size: 0, aggs: {parts: {nested: {path: 'parts'}, ...inner}}};
      const sharded = (await both('POST', '/items/_search', body, 200)).body.aggregations;
      assert.deepEqual(sharded, (await call(single, 'POST', '/items/_search', body)).body.aggregations, JSON.stringify(body));
      if (query.match_all && inner.aggs) assert.ok(sharded.parts.doc_count > 100 && sharded.parts.tags.sum_other_doc_count > 0 && sharded.parts.tags.buckets.length === 4, JSON.stringify(sharded));
      groupings++;
    }
  }
  assert.ok(keyPages > 20, `${keyPages} pages of keys`);
  const spread = (await call(single, 'POST', '/items/_search', {size: 0, aggs: buckets})).body.aggregations;
  const whole = (await call(single, 'POST', '/items/_search', {size: 0, aggs: filled})).body.aggregations;
  const derived = (await call(single, 'POST', '/items/_search', {size: 0, aggs: pipelines})).body.aggregations;
  assert.ok(Object.values(whole).filter(({buckets}) => buckets.some(bucket => bucket.doc_count === 0)).length >= 3 && derived.gaps.buckets.some(bucket => bucket.change?.value < 0) && derived.days_max_bucket.value > 1, 'the pipelines have content');
  assert.ok(spread.steps.buckets.length > 20 && spread.days.buckets.length > 20 && spread.full.buckets.length > 0
    && spread.families.buckets.every(bucket => bucket.models.value > 10) && spread.full.buckets.length < 16 && spread.one.sum_other_doc_count > 0 && spread.onlyA.avg_price.value !== null, 'the aggregations have content');

  // Known IDs, in request order, across shards, with duplicates and misses.
  const wanted = ['bulk-150', 'absent', 'plain', 'bulk-151', 'bulk-150', 'caf\u00e9', 'single-13', ...[...chosen].slice(0, 5)];
  const fetched = await call(router, 'POST', '/items/_mget', {ids: wanted});
  const plainFetched = await call(single, 'POST', '/items/_mget', {ids: wanted});
  assert.deepEqual(fetched.body.docs.map(doc => [doc._id, doc.found, doc._source]), plainFetched.body.docs.map(doc => [doc._id, doc.found, doc._source]));
  assert.deepEqual(fetched.body.docs.map(doc => doc._id), wanted);

  // The members decide about access. The router adds and keeps nothing.
  const anonymous = {http: router.http};
  const reader = {http: router.http, token: tokens.reader};
  assert.equal((await call(anonymous, 'GET', '/')).status, 200);
  assert.equal((await call(anonymous, 'GET', '/healthz')).status, 200);
  for (const [method, path, body] of [['POST', '/items/_search', {}], ['POST', '/items/_count', {}], ['GET', '/items/_doc/plain'],
    ['POST', '/items/_mget', {ids: ['plain']}], ['PUT', '/items/_doc/denied', source(1)], ['DELETE', '/items'], ['PUT', '/denied', {mappings}]]) {
    assert.equal((await call(anonymous, method, path, body)).status, 401, `${method} ${path} without a token`);
    assert.equal((await call({http: router.http, token: randomBytes(32).toString('hex')}, method, path, body)).status, 401);
  }
  assert.equal((await call(reader, 'POST', '/items/_count', {})).body.count, model.size);
  assert.equal((await call(reader, 'POST', '/items/_search', {sort: [{n: 'asc'}], size: 3})).body.hits.hits.length, 3);
  assert.deepEqual((await call(reader, 'GET', '/items/_source/plain')).body, model.get('plain'));
  for (const [method, path, body] of [['PUT', '/items/_doc/denied', source(1)], ['POST', '/items/_doc', source(1)], ['DELETE', '/items/_doc/plain'],
    ['POST', '/items/_delete_by_query', {query: {match_all: {}}}], ['DELETE', '/items'], ['PUT', '/denied', {mappings}], ['POST', '/other/_count', {}]]) {
    assert.equal((await call(reader, method, path, body)).status, 403, `${method} ${path} as a reader`);
  }
  const deniedBulk = await call(reader, 'POST', '/items/_bulk', `${JSON.stringify({index: {_id: idOn(0, 'denied')}})}\n{}\n${JSON.stringify({index: {_id: idOn(1, 'denied')}})}\n{}\n`, true);
  assert.equal(deniedBulk.status, 403, JSON.stringify(deniedBulk));
  assert.equal((await call(router, 'POST', '/items/_count', {})).body.count, model.size);

  // What the router does not merge, it refuses.
  for (const [method, path, body, code] of [
    ['POST', '/items/_search', {aggs: {kinds: {terms: {field: 'kind'}, aggs: {c: {cardinality: {field: 'kind', rustsearch_values: true}}}}}}, 400],
    ['POST', '/items/_search', {aggs: {kinds: {terms: {field: 'kind'}, aggs: {c: {cardinality: {field: 'price'}}}}}}, 400],
    ['POST', '/items/_search', {aggs: {kinds: {terms: {field: 'kind'}, aggs: {c: {terms: {field: 'n'}}}}}}, 400],
    ['POST', '/items/_search', {aggs: {n: {terms: {field: 'n', order: {_key: 'asc'}}}}}, 400],
    ['POST', '/items/_search', {aggs: {h: {histogram: {field: 'n', interval: 0.001}}}}, 400],
    ['POST', '/items/_search', {aggs: {h: {histogram: {field: 'n', interval: 10}}, s: {sum_bucket: {buckets_path: 'other>_count'}}}}, 400],
    ['POST', '/items/_search', {aggs: {h: {histogram: {field: 'n', interval: 10, min_doc_count: 1}, aggs: {r: {cumulative_sum: {buckets_path: '_count'}}}}}}, 400],
    ['POST', '/items/_search', {aggs: {h: {date_histogram: {field: 'at', calendar_interval: 'day'}, aggs: {r: {cumulative_sum: {buckets_path: '_count'}}}}}}, 400],
    ['POST', '/items/_search', {aggs: {c: {composite: {size: 5, sources: [{k: {terms: {field: 'kind'}}}]}}, m: {min: {field: 'n'}}}}, 400],
    ['POST', '/items/_search', {aggs: {c: {composite: {size: 1001, sources: [{k: {terms: {field: 'kind'}}}]}}}}, 400],
    ['POST', '/items/_search', {aggs: {p: {nested: {path: 'kind'}}}}, 400],
    ['POST', '/items/_search', {aggs: {s: {sum: {field: 'n'}}}, aggregations: {s: {sum: {field: 'n'}}}}, 400],
    ['POST', '/items/_search', {aggs: {s: {sum: {field: 'absent'}}}}, 400],
    ['POST', '/items/_search', {query: {match_all: {}}, search_after: [1]}, 400],
    ['POST', '/items/_search', {sort: [{n: 'asc'}], search_after: [1, 'a']}, 400],
    ['POST', '/items/_search', {sort: [{n: 'asc'}, {_id: 'asc'}], search_after: [1]}, 400],
    ['POST', '/items/_search', {sort: [{kind: 'asc'}, {_id: 'asc'}], search_after: ['a', 'a']}, 400],
    ['POST', '/items/_search', {sort: [{n: 'asc'}, {_id: 'asc'}], search_after: [1, 'a'], from: 1}, 400],
    ['POST', '/items/_search', {sort: [{n: 'asc'}, {_id: 'asc'}], from: 1}, 400],
    ['POST', '/items/_search', {size: 5000, from: 5001}, 400],
    ['POST', '/items/_search?size=1', {}, 400],
    ['POST', '/items/_count', {query: {match_all: {}}, size: 1}, 400],
    ['POST', '/items/_mget', {ids: []}, 400],
    ['POST', '/items/_mget', {docs: [{_id: 'plain'}]}, 400],
    ['POST', '/items/_delete_by_query?max_docs=1', {query: {match_all: {}}}, 400],
    ['POST', '/items/_delete_by_query', {query: {match_all: {}}, max_docs: 1}, 400],
    ['POST', '/items/_delete_by_query?max%5Fdocs=1', {query: {match_all: {}}}, 400], ['POST', '/items/_update_by_query?refresh=true&%6Dax_docs=1', {}, 400],
    ['POST', '/items/_update_by_query?wait_for_completion=false', {}, 400],
    ['POST', '/items/_update_by_query?max_docs=1', {}, 400], ['POST', '/items/_update_by_query', {max_docs: 1}, 400],
    ['POST', '/items/_update_by_query', {script: {source: 'ctx._source.n = 1'}}, 400],
    ['POST', '/items/_explain/plain', {query: {match_all: {}}}, 404],
    ['POST', '/items/_msearch', {}, 404],
    ['GET', '/_cat/indices', undefined, 400],
    ['POST', '/_bulk', {}, 400],
    ['POST', '/Items/_count', {}, 400],
    ['PATCH', '/items/_doc/plain', {}, 405],
    ['POST', '/items/_search', {query: {no_such_query: {}}}, 400],
  ]) {
    const reply = await call(router, method, path, body);
    assert.equal(reply.status, code, `${method} ${path} ${JSON.stringify(body)}: ${JSON.stringify(reply)}`);
  }

  // Delete by query runs on every shard.
  const removal = {query: {range: {n: {gte: 380}}}};
  const removed = await both('POST', '/items/_delete_by_query', removal, 200);
  assert.equal(removed.body.deleted, 20);
  assert.equal(removed.body.total, 20);
  for (const [id, entry] of [...model]) if (entry.n >= 380) model.delete(id);
  assert.equal((await call(router, 'POST', '/items/_refresh')).status, 200);
  assert.equal((await call(router, 'POST', '/items/_count', {})).body.count, model.size);

  // Update by query adds to a long field on every shard, once per document.
  const step = {source: 'ctx._source.band += params.delta', params: {delta: 4}};
  const raised = await both('POST', '/items/_update_by_query', {query: {bool: {filter: [{exists: {field: 'band'}}, {range: {n: {lt: 200}}}]}}, script: step}, 200);
  let changed = 0;
  for (const entry of model.values()) if (entry.band !== undefined && entry.n < 200) { entry.band += 4; changed++; }
  assert.ok(changed > 100);
  assert.deepEqual([raised.body.total, raised.body.updated, raised.body.deleted], [changed, changed, 0]);
  const rewritten = await both('POST', '/items/_update_by_query', undefined, 200);
  assert.equal(rewritten.body.updated, model.size);
  assert.equal((await call(router, 'POST', '/items/_refresh')).status, 200);
  // Half of the IDs are on the other shard, so both shards must have added.
  for (const [id, entry] of [...model].slice(0, 60)) {
    const stored = await call(router, 'GET', `/items/_source/${encodeURIComponent(id)}`);
    assert.deepEqual(stored.body, entry, id);
  }

  // Concurrent writers through the router while shard 0 loses its leader.
  const outcomes = new Map();
  const totals = {acknowledged: 0, unavailable: 0, unknown: 0};
  let serial = 0, writing = true;
  async function writer() {
    while (writing) {
      const n = 1000 + serial++;
      const id = `w${n}`;
      const reply = await call(router, 'PUT', `/items/_create/${id}`, source(n));
      if (reply.status === 201) {
        outcomes.set(id, {outcome: 'acknowledged', source: source(n), seq: reply.body._seq_no, term: reply.body._primary_term});
        totals.acknowledged++;
      } else if (reply.status === 503 && ['shard_unavailable', 'cluster_write_pending'].includes(kind(reply))) {
        // No member accepted it, or the leader says it was not applied.
        outcomes.set(id, {outcome: 'refused'});
        totals.unavailable++;
      } else {
        assert.ok(reply.status === 0 || (reply.status === 504 && kind(reply) === 'shard_outcome_unknown')
          || (reply.status === 500 && kind(reply) === 'publication_uncertain') || reply.status === 429,
        `unexpected answer ${JSON.stringify(reply)}`);
        outcomes.set(id, {outcome: reply.status === 429 ? 'refused' : 'unknown', source: source(n)});
        totals.unknown++;
      }
    }
  }
  async function progress(count, shard, label) {
    const reached = () => [...outcomes].filter(([id, entry]) => entry.outcome === 'acknowledged' && (shard === undefined || shardOf(id, SHARDS) === shard)).length;
    const before = reached();
    // Slow is not stopped: every new acknowledged write restarts the minute.
    let seen = before, until = performance.now() + remaining(60000);
    while (reached() < before + count) {
      if (reached() > seen) [seen, until] = [reached(), performance.now() + remaining(60000)];
      assert.ok(performance.now() < until, `${label}: writes stopped ${JSON.stringify(totals)}`);
      await delay(50);
    }
  }
  const writers = [writer(), writer(), writer(), writer()];
  await progress(40, undefined, 'warm-up');
  const first = await leader(groups[0], 'before the kill', false);
  await kill(first);
  // The other shard never notices, and shard 0 elects a new leader.
  await progress(30, 1, 'shard 1 while shard 0 elects');
  await progress(30, 0, 'shard 0 after its leader died');
  await startMember(first);
  await progress(20, 0, 'shard 0 with its member back');

  // Shard 1 loses its majority: its IDs are refused and shard 0 keeps
  // writing. The member that is left still answers reads with what it holds.
  const lost = groups[1].slice(0, 2);
  for (const node of lost) await kill(node);
  // A write for shard 1 now waits about ten seconds for a leader, so the
  // writers reach shard 0 less often.
  await progress(8, 0, 'shard 0 while shard 1 has no majority');
  const onZero = [...model.keys()].find(id => shardOf(id, SHARDS) === 0);
  const onOne = [...model.keys()].find(id => shardOf(id, SHARDS) === 1);
  assert.deepEqual((await call(router, 'GET', `/items/_source/${onZero}`)).body, model.get(onZero));
  assert.deepEqual((await call(router, 'GET', `/items/_source/${onOne}`)).body, model.get(onOne));
  const stale = await call(router, 'POST', '/items/_search', {query: {range: {n: {lt: 400}}}, sort: [{n: 'asc'}], size: 1000, _source: false});
  assert.equal(stale.status, 200, JSON.stringify(stale).slice(0, 300));
  assert.deepEqual(stale.body.hits.hits.map(hit => hit._id).sort(), [...model.keys()].sort());
  const mixed = await call(router, 'POST', '/items/_bulk',
    `${JSON.stringify({index: {_id: idOn(1, 'mixed')}})}\n${JSON.stringify(source(2))}\n${JSON.stringify({index: {_id: idOn(0, 'mixed')}})}\n${JSON.stringify(source(1))}\n`, true);
  assert.deepEqual(mixed.body?.items?.map(item => item.index._id), [idOn(1, 'mixed'), idOn(0, 'mixed')]);
  assert.equal(mixed.status, 200, JSON.stringify(mixed));
  assert.equal(mixed.body.errors, true);
  const byShard = new Map(mixed.body.items.map(item => [shardOf(item.index._id, SHARDS), item.index]));
  assert.equal(byShard.get(0).status, 201);
  assert.ok([503, 504].includes(byShard.get(1).status), JSON.stringify(byShard.get(1)));
  assert.match(byShard.get(1).error.type, /^(shard_unavailable|shard_outcome_unknown|cluster_write_pending|cluster_not_leader)$/);
  model.set(idOn(0, 'mixed'), source(1));
  const mixedLost = mixed.body.items.find(item => item.index.status !== 201).index;
  // With no member of shard 1 left, a read over all shards says so instead
  // of answering with half the documents.
  await kill(groups[1][2]);
  for (const [method, path, body] of [['POST', '/items/_search', {query: {match_all: {}}}], ['POST', '/items/_count', {}],
    ['GET', `/items/_source/${onOne}`], ['POST', '/items/_mget', {ids: [onZero, onOne]}], ['POST', '/items/_refresh']]) {
    const reply = await call(router, method, path, body);
    assert.equal(reply.status, 503, `${method} ${path}: ${JSON.stringify(reply).slice(0, 300)}`);
    assert.equal(kind(reply), 'shard_unavailable');
  }
  assert.deepEqual((await call(router, 'GET', `/items/_source/${onZero}`)).body, model.get(onZero));
  assert.deepEqual((await call(router, 'POST', '/items/_mget', {ids: [onZero]})).body.docs[0]._source, model.get(onZero));
  for (const node of groups[1]) await startMember(node);
  await progress(30, 1, 'shard 1 with its majority back');
  writing = false;
  await Promise.all(writers);

  // At rest: every acknowledged write is on the shard of its ID with the
  // revision that was answered, every refused write is nowhere, and a
  // write without an answer is whole or absent.
  assert.equal((await call(router, 'POST', '/items/_refresh')).status, 200);
  stored = await placement('at rest');
  let landed = 0;
  for (const [id, entry] of outcomes) {
    const found = stored.get(id);
    if (entry.outcome === 'acknowledged') {
      assert.deepEqual(found && {source: found.source, seq: found.seq, term: found.term}, {source: entry.source, seq: entry.seq, term: entry.term}, `acknowledged ${id}`);
    } else if (entry.outcome === 'refused') {
      assert.equal(found, undefined, `refused write ${id} was applied`);
    } else if (found) {
      assert.deepEqual(found.source, entry.source);
      landed++;
    }
  }
  const mixedLanded = stored.has(mixedLost._id) ? 1 : 0;
  if (mixedLost.status === 503) assert.equal(mixedLanded, 0, 'a refused bulk item was applied');
  for (const [id, entry] of model) assert.deepEqual(stored.get(id)?.source, entry, id);
  assert.equal(stored.size, model.size + totals.acknowledged + landed + mixedLanded, 'unknown documents');
  const final = await call(router, 'POST', '/items/_count', {});
  assert.equal(final.body.count, stored.size);
  const everything = await call(router, 'POST', '/items/_search', {query: {match_all: {}}, sort: [{n: 'desc'}, {_id: 'asc'}], size: 10, _source: false});
  assert.deepEqual(everything.body.hits.hits.map(hit => hit._id),
    [...stored].sort((a, b) => b[1].source.n - a[1].source.n || (a[0] < b[0] ? -1 : 1)).slice(0, 10).map(([id]) => id));

  // Removal reaches every shard.
  assert.deepEqual((await call(router, 'DELETE', '/items')).body, {acknowledged: true});
  for (const members of groups) {
    const lead = await leader(members, 'after removal');
    assert.equal((await call(lead, 'HEAD', '/items')).status, 404);
  }
  assert.equal((await call(router, 'DELETE', '/items')).status, 404);

  // A creation or removal that reached one shard is finished by a repeat.
  const leads = [];
  for (const members of groups) leads.push(await leader(members, 'before a partial creation'));
  for (const lead of leads) {
    assert.equal((await call(lead, 'PUT', '/partial', {mappings})).status, 200);
    assert.equal((await call(router, 'PUT', '/partial', {mappings})).status, 200);
    for (const each of leads) assert.equal((await call(each, 'HEAD', '/partial')).status, 200);
    assert.equal((await call(lead, 'DELETE', '/partial')).status, 200);
    assert.deepEqual((await call(router, 'DELETE', '/partial')).body, {acknowledged: true});
    for (const each of leads) assert.equal((await call(each, 'HEAD', '/partial')).status, 404);
  }
  // Not when the shard that has the index holds another mapping.
  assert.equal((await call(leads[1], 'PUT', '/partial', {mappings: {properties: {n: {type: 'keyword'}}}})).status, 200);
  const differs = await call(router, 'PUT', '/partial', {mappings});
  assert.equal(differs.status, 502, JSON.stringify(differs));
  assert.equal(kind(differs), 'shards_disagree');
  assert.deepEqual(differs.body.error.shard_statuses, [200, 400]);
  assert.equal((await call(router, 'DELETE', '/partial')).status, 200);

  // Custom routing and compressed bodies are refused, not ignored.
  assert.equal((await call(router, 'PUT', '/routed', {mappings})).status, 200);
  assert.equal((await call(router, 'PUT', '/routed/_doc/x?routing=a', source(1))).status, 400);
  assert.equal((await call(router, 'GET', '/routed/_doc/x')).status, 404);
  const packed = await fetch(`http://127.0.0.1:${router.http}/routed/_doc/x`, {method: 'PUT', body: '{}',
    headers: {authorization: `Bearer ${router.token}`, 'content-type': 'application/json', 'content-encoding': 'gzip'}});
  assert.equal(packed.status, 415);

  console.log(`Shard checks passed: ${SHARDS} shards of 3 members, ${stored.size} documents placed by ID (${perShard.join(' and ')} before the writers), `
    + `${pages} sorted pages, ${queries.length} counts, ${groupings} aggregations, ${keyPages} pages of keys, ${walked} hits behind cursors and ${viewed} hits of a point in time or scroll equal to one unsharded server, ${totals.acknowledged} writes acknowledged, `
    + `${totals.unavailable} refused and ${totals.unknown} without an answer (${landed} of them stored) across a lost leader and a lost majority, ${requests} requests`);
} finally {
  for (const child of children) child.kill('SIGKILL');
}
