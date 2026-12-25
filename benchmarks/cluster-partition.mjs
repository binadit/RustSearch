// Unix. Start, partition and SIGKILL only direct children on fresh loopback
// data. No existing server address or data directory is accepted.
// Each member reaches every peer through a local TCP relay owned by this
// script, so a link can be cut in one direction without privileges.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {chmodSync, existsSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {connect, createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';
import {isDeepStrictEqual} from 'node:util';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32',
  'Usage: node benchmarks/cluster-partition.mjs BINARY (Unix only)');
const deadline = performance.now() + 420000;
function remaining(ms) {
  const available = Math.floor(deadline - performance.now());
  assert.ok(available > 0, 'overall deadline exceeded');
  return Math.min(ms, available);
}

const SIZE = 3;
const members = [...Array(SIZE).keys()];
const root = mkdtempSync(join(tmpdir(), 'rustsearch-cluster-'));

function listen(server) {
  return new Promise((done, fail) => {
    server.once('error', fail);
    server.listen(0, '127.0.0.1', () => done(server.address().port));
  });
}
async function freePort() {
  const server = createServer();
  const port = await listen(server);
  await new Promise(done => server.close(done));
  return port;
}

const http = [], peer = [];
for (const _ of members) {
  http.push(await freePort());
  peer.push(await freePort());
}

// links[from][to] relays what `from` sends to `to`.
const links = [];
for (const from of members) {
  links.push([]);
  for (const to of members) {
    if (from === to) {
      links[from].push(null);
      continue;
    }
    const link = {blocked: false, sockets: new Set(), port: 0, server: null};
    link.server = createServer(socket => {
      if (link.blocked) {
        socket.destroy();
        return;
      }
      const up = connect(peer[to], '127.0.0.1');
      for (const [a, b] of [[socket, up], [up, socket]]) {
        link.sockets.add(a);
        a.on('error', () => {});
        a.on('close', () => {
          link.sockets.delete(a);
          b.destroy();
        });
        a.pipe(b);
      }
    });
    link.port = await listen(link.server);
    links[from].push(link);
  }
}
function cut(from, to, blocked) {
  const link = links[from][to];
  link.blocked = blocked;
  if (blocked) for (const socket of [...link.sockets]) socket.destroy();
}
const others = member => members.filter(other => other !== member);
function isolate(member, blocked, direction = 'both') {
  for (const other of others(member)) {
    if (direction !== 'in') cut(member, other, blocked);
    if (direction !== 'out') cut(other, member, blocked);
  }
}
function heal() {
  for (const member of members) isolate(member, false);
}

for (const member of members) {
  const file = join(root, `member-${member}.json`);
  writeFileSync(file, JSON.stringify({
    group: '5ca1ab1e5ca1ab1e5ca1ab1e5ca1ab1e',
    id: member + 1,
    secret: 'disposable probe secret, never used elsewhere',
    // A short log, so that members that miss a fault round need a state transfer.
    retain: 6,
    members: members.map(other => ({
      id: other + 1,
      peer: `127.0.0.1:${other === member ? peer[other] : links[member][other].port}`,
      http: `127.0.0.1:${http[other]}`
    }))
  }), {mode: 0o600});
  chmodSync(file, 0o600);
}

// Every member loads the same fresh grants. They exist only in this run.
const tokens = {admin: randomBytes(32).toString('hex'), reader: randomBytes(32).toString('hex')};
const grants = join(root, 'tokens');
writeFileSync(grants, `${tokens.admin} admin\n${tokens.reader} read:items\n`, {mode: 0o600});
chmodSync(grants, 0o600);

const running = members.map(() => null);
// A failed or interrupted run must not leave a member behind.
const children = new Set();
// An error outside the main block must not leave a child either.
process.on('exit', () => {
  for (const child of children) child.kill('SIGKILL');
});
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) {
  process.once(signal, () => {
    for (const child of children) child.kill('SIGKILL');
    process.exit(1);
  });
}
async function start(member) {
  assert.equal(running[member], null);
  const child = spawn(resolve(binary), ['--data', join(root, `data-${member}`),
    '--bind', `127.0.0.1:${http[member]}`, '--cluster', join(root, `member-${member}.json`),
    '--auth-file', grants],
  {stdio: ['ignore', 'pipe', 'pipe']});
  children.add(child);
  child.once('close', () => children.delete(child));
  const stopped = new Promise(done => {
    child.once('error', () => done({code: -1}));
    child.once('close', (code, signal) => done({code, signal}));
  });
  const state = {child, stopped, notes: ''};
  child.stderr.setEncoding('utf8').on('data', text => {
    state.notes = (state.notes + text).slice(-4000);
  });
  const lines = createInterface({input: child.stdout});
  const greeting = await Promise.race([
    lines[Symbol.asyncIterator]().next().then(line => line.value),
    delay(remaining(60000)).then(() => undefined)
  ]);
  lines.close();
  if (greeting !== `RustSearch listening on http://127.0.0.1:${http[member]}`) {
    child.kill('SIGKILL');
    assert.fail(`member ${member} did not start: ${state.notes}`);
  }
  running[member] = state;
}
async function kill(member) {
  const state = running[member];
  running[member] = null;
  state.child.kill('SIGKILL');
  await state.stopped;
}

async function call(member, method, path, body, token = tokens.admin) {
  const bulk = typeof body === 'string';
  // Outside the try, so that the overall deadline ends the run instead of
  // looking like a member that does not answer.
  const limit = remaining(25000);
  try {
    const response = await fetch(`http://127.0.0.1:${http[member]}${path}`, {
      method, body: body === undefined ? undefined : bulk ? body : JSON.stringify(body),
      redirect: 'error', signal: AbortSignal.timeout(limit),
      headers: {'content-type': bulk ? 'application/x-ndjson' : 'application/json',
        ...(token ? {authorization: `Bearer ${token}`} : {})}
    });
    const text = await response.text();
    return {status: response.status, body: text ? JSON.parse(text) : null};
  } catch (error) {
    // A refused connection never reached a member. Anything else might have.
    return {status: error?.cause?.code === 'ECONNREFUSED' ? -1 : 0, body: null};
  }
}
const REFUSALS = ['cluster_not_leader', 'cluster_write_pending'];
// ack: applied. refused: must never apply. uncertain: either, on every member alike.
function classify(reply, context) {
  const type = reply.body?.error?.type;
  if (reply.status >= 200 && reply.status < 300) return 'ack';
  if (reply.status === 503 && REFUSALS.includes(type)) return 'refused';
  if (reply.status === 409 || reply.status === 429 || reply.status === -1) return 'refused';
  if (reply.status === 0 || (reply.status === 500 && type === 'publication_uncertain')) return 'uncertain';
  assert.fail(`${context} returned ${reply.status} ${type}`);
}

const status = async member => (await call(member, 'GET', '/_rustsearch/replication')).body;
const live = () => members.filter(member => running[member]);
async function leader(candidates = live(), wait = 60000) {
  const until = performance.now() + remaining(wait);
  while (performance.now() < until) {
    const states = await Promise.all(candidates.map(status));
    const leading = candidates.filter((_, i) => states[i]?.role === 'leader');
    if (leading.length === 1 && states.every(state =>
      state?.leader === `http://127.0.0.1:${http[leading[0]]}` && state.error === false)) {
      return leading[0];
    }
    await delay(100);
  }
  assert.fail('no agreed leader among members ' + candidates.join(','));
}

// Model per document ID: the acknowledged row, plus outcomes that may or
// may not have been applied since.
const model = new Map();
let serial = 0;
const totals = {ack: 0, refused: 0, uncertain: 0};
// Process IDs of members that adopted a peer's state instead of its log.
const adopters = new Set();
const row = (ack, source) => ({_source: source, _version: ack._version, _seq_no: ack._seq_no, _primary_term: ack._primary_term});

async function writer(number, control) {
  const ids = [...Array(8).keys()].map(k => `w${number}-${k}`);
  for (const id of ids) if (!model.has(id)) model.set(id, {row: null, maybe: null});
  let target = number % SIZE;
  while (!control.stop) {
    const usable = ids.filter(id => model.get(id).maybe === null);
    if (usable.length === 0) {
      await delay(100);
      continue;
    }
    const id = usable[Math.floor(Math.random() * usable.length)];
    const record = model.get(id);
    const choice = Math.random();
    const source = {n: ++serial, label: `writer ${number} serial ${serial}`};
    let reply, apply, intended;
    if (record.row === null || choice < 0.3) {
      reply = await call(target, 'PUT', `/items/_doc/${id}`, source);
      intended = [[id, source]];
      apply = () => { record.row = row(reply.body, source); };
    } else if (choice < 0.55) {
      const merged = {...record.row._source, n: source.n};
      reply = await call(target, 'POST',
        `/items/_update/${id}?if_seq_no=${record.row._seq_no}&if_primary_term=${record.row._primary_term}`,
        {doc: {n: source.n}});
      intended = [[id, merged]];
      apply = () => { record.row = row(reply.body, merged); };
    } else if (choice < 0.75) {
      reply = await call(target, 'DELETE', `/items/_doc/${id}`);
      intended = [[id, null]];
      apply = () => { record.row = null; };
    } else {
      const second = usable.find(other => other !== id);
      const pair = second ? [id, second] : [id];
      const sources = pair.map(() => ({n: ++serial, label: `writer ${number} bulk ${serial}`}));
      reply = await call(target, 'POST', '/items/_bulk',
        pair.map((key, i) => JSON.stringify({index: {_id: key}}) + '\n' + JSON.stringify(sources[i]) + '\n').join(''));
      intended = pair.map((key, i) => [key, sources[i]]);
      apply = () => {
        assert.equal(reply.body.errors, false);
        pair.forEach((key, i) => { model.get(key).row = row(reply.body.items[i].index, sources[i]); });
      };
    }
    const outcome = classify(reply, 'write');
    totals[outcome]++;
    control[outcome] = (control[outcome] ?? 0) + 1;
    if (outcome === 'ack') apply();
    if (outcome === 'uncertain') for (const [key, value] of intended) model.get(key).maybe = [value];
    if (outcome !== 'ack') {
      target = (target + 1) % SIZE;
      await delay(50);
    }
  }
}

async function converge(label) {
  heal();
  for (const member of members) if (!running[member]) await start(member);
  const until = performance.now() + remaining(90000);
  for (;;) {
    await leader(members);
    const states = await Promise.all(members.map(status));
    if (states.every(state => state && state.applied === state.last && state.last === states[0].last
      && state.commit === state.last && state.error === false)) {
      states.forEach((state, member) => {
        if (state.adopted > 0) adopters.add(running[member].child.pid);
        assert.ok(state.last - state.base < 20, `${label}: member ${member} kept ${state.last - state.base} entries`);
      });
      break;
    }
    assert.ok(performance.now() < until, `${label}: members did not converge ${JSON.stringify(states)}`);
    await delay(100);
  }
  const ids = [...model.keys()].sort();
  const views = [];
  for (const member of members) {
    const docs = [];
    for (let at = 0; at < ids.length; at += 256) {
      const reply = await call(member, 'POST', '/items/_mget', {ids: ids.slice(at, at + 256)});
      assert.equal(reply.status, 200, `${label}: mget on member ${member}`);
      docs.push(...reply.body.docs);
    }
    const count = await call(member, 'GET', '/items/_count');
    assert.equal(count.body?.count, docs.filter(doc => doc.found).length, `${label}: unexpected documents on member ${member}`);
    views.push(docs);
  }
  for (const member of members.slice(1)) {
    assert.ok(isDeepStrictEqual(views[member], views[0]), `${label}: member ${member} differs from member 0`);
  }
  ids.forEach((id, i) => {
    const doc = views[0][i], record = model.get(id);
    const actual = doc.found ? {_source: doc._source, _version: doc._version, _seq_no: doc._seq_no, _primary_term: doc._primary_term} : null;
    if (!isDeepStrictEqual(actual, record.row)) {
      const allowed = record.maybe?.some(source => isDeepStrictEqual(actual?._source ?? null, source));
      assert.ok(allowed, `${label}: ${id} holds ${JSON.stringify(actual)}, acknowledged ${JSON.stringify(record.row)}, uncertain ${JSON.stringify(record.maybe)}`);
      record.row = actual;
    }
    record.maybe = null;
  });
}

async function round(label, fault) {
  const control = {stop: false};
  const writers = [0, 1, 2, 3].map(number => writer(number, control));
  let failure;
  try {
    await delay(1500);
    await fault(control);
  } catch (error) {
    failure = error;
  }
  heal();
  control.stop = true;
  await Promise.all(writers);
  if (failure) throw failure;
  await converge(label);
  console.log(`${label}: ok (${control.ack ?? 0} acknowledged, ${control.refused ?? 0} refused, ${control.uncertain ?? 0} uncertain)`);
}
const follower = lead => others(lead)[Math.floor(Math.random() * (SIZE - 1))];
async function progress(control, label, count = 3) {
  const before = control.ack ?? 0;
  const until = performance.now() + remaining(60000);
  while ((control.ack ?? 0) < before + count) {
    assert.ok(performance.now() < until, `${label}: the majority made no progress`);
    await delay(100);
  }
}

// Setup without a fault. An election on a busy machine can still refuse a
// write with 503, which says that nothing was applied. Any other answer counts.
async function settle(method, path, body) {
  const until = performance.now() + remaining(60000);
  for (;;) {
    const reply = await call(await leader(), method, path, body);
    if (classify(reply, `${method} ${path}`) !== 'refused') return reply;
    assert.ok(performance.now() < until, `${method} ${path} stays refused`);
    await delay(100);
  }
}

try {
  for (const member of members) await start(member);
  const mapping = {mappings: {properties: {n: {type: 'long'}, label: {type: 'text'}}}};
  assert.equal((await settle('PUT', '/items', mapping)).status, 200);

  // Grants hold on every member, leader or not.
  assert.equal((await settle('PUT', '/items/_doc/grant', {n: 0})).status, 201);
  assert.equal((await settle('DELETE', '/items/_doc/grant')).status, 200);
  await converge('grants');
  for (const member of members) {
    assert.equal((await call(member, 'GET', '/items/_count', undefined, null)).status, 401);
    assert.equal((await call(member, 'GET', '/items/_count', undefined, tokens.reader)).status, 200);
    assert.equal((await call(member, 'PUT', '/items/_doc/denied', {n: 1}, tokens.reader)).status, 403);
    assert.equal((await call(member, 'GET', '/_rustsearch/replication', undefined, tokens.reader)).status, 403);
    assert.equal((await call(member, 'PUT', '/other', mapping, tokens.reader)).status, 403);
  }
  model.set('denied', {row: null, maybe: null});
  model.set('grant', {row: null, maybe: null});

  // A member that was down replays index removal and re-creation in order.
  {
    const down = follower(await leader());
    assert.equal((await settle('PUT', '/scratch', mapping)).status, 200);
    assert.equal((await settle('PUT', '/scratch/_doc/old', {n: 1})).status, 201);
    await converge('setup');
    await kill(down);
    assert.equal((await settle('DELETE', '/scratch')).status, 200);
    assert.equal((await settle('PUT', '/scratch', mapping)).status, 200);
    const fresh = await settle('PUT', '/scratch/_doc/new', {n: 2});
    assert.equal(fresh.status, 201);
    await converge('index replay');
    for (const member of members) {
      assert.equal((await call(member, 'GET', '/scratch/_doc/old')).status, 404);
      const doc = (await call(member, 'GET', '/scratch/_doc/new')).body;
      assert.deepEqual([doc._seq_no, doc._primary_term], [fresh.body._seq_no, fresh.body._primary_term]);
    }
    assert.equal((await settle('DELETE', '/scratch')).status, 200);
    await converge('index removal');
    for (const member of members) {
      assert.equal((await call(member, 'GET', '/scratch/_count')).status, 404);
      assert.ok(!existsSync(join(root, `data-${member}`, 'index-scratch')));
    }
    console.log('index replay: ok');
  }

  await round('isolated follower', async control => {
    const lead = await leader(), lone = follower(lead);
    isolate(lone, true);
    const refused = await call(lone, 'PUT', '/items/_doc/direct-follower', {n: ++serial});
    assert.equal(refused.status, 503);
    assert.equal(refused.body.error.type, 'cluster_not_leader');
    model.set('direct-follower', {row: null, maybe: null});
    await progress(control, 'isolated follower');
  });

  let resolved = 0;
  await round('isolated leader', async control => {
    const old = await leader();
    isolate(old, true);
    // The old leader cannot know yet. It must not acknowledge anything.
    const source = {n: ++serial, label: 'written to a deposed leader'};
    model.set('direct-leader', {row: null, maybe: null});
    const stale = call(old, 'PUT', '/items/_doc/direct-leader', source);
    const next = await leader(others(old));
    assert.notEqual(next, old);
    await progress(control, 'isolated leader');
    // Logged without a majority, or refused behind another writer's
    // unresolved entry for this index. Never acknowledged.
    const reply = await stale;
    const first = classify(reply, 'deposed leader write');
    assert.notEqual(first, 'ack', 'a leader without a majority acknowledged a write');
    let blocked = await call(old, 'PUT', '/items/_doc/direct-leader', source);
    if (blocked.status === 500) {
      // The entry that refused the first write was confirmed by answers that
      // were already under way. Then this write is the one that waits. With
      // the first write in the log, the server may never take a second one.
      assert.equal(first, 'refused', 'a second write was logged behind an unresolved one');
      assert.equal(classify(blocked, 'second deposed leader write'), 'uncertain');
      resolved++;
      blocked = await call(old, 'PUT', '/items/_doc/direct-leader', source);
    }
    assert.equal(blocked.status, 503);
    assert.equal(blocked.body.error.type, 'cluster_write_pending');
    // Only the majority side may have changed anything the old leader serves.
    assert.equal((await call(old, 'GET', '/items/_doc/direct-leader')).status, 404);
  });
  // The entry never left the isolated member, so the majority replaced it.
  for (const member of members) {
    assert.equal((await call(member, 'GET', '/items/_doc/direct-leader')).status, 404);
  }

  await round('one-way links', async control => {
    const lead = await leader(), deaf = follower(lead);
    // Hears nothing, keeps asking for votes. Safety must hold through the churn.
    isolate(deaf, true, 'in');
    await delay(4000);
    isolate(deaf, false);
    const mute = follower(await leader());
    // Hears everything, answers nobody. The other two remain a majority.
    isolate(mute, true, 'out');
    await progress(control, 'one-way links');
  });

  // A leader whose appends arrive but whose answers are lost cannot confirm
  // a write that its followers hold. It must not report it as refused.
  const deaf = {n: ++serial, label: 'confirmed after the answers returned'};
  model.set('direct-deaf', {row: null, maybe: null});
  {
    // No other writer runs, so this entry is the one left unresolved.
    const lead = await leader();
    isolate(lead, true, 'in');
    const reply = await call(lead, 'PUT', '/items/_doc/direct-deaf', deaf);
    assert.equal(reply.status, 500, 'an unconfirmed write was not reported as uncertain');
    assert.equal(reply.body.error.type, 'publication_uncertain');
    model.get('direct-deaf').maybe = [deaf];
    assert.equal((await call(lead, 'GET', '/items/_doc/direct-deaf')).status, 404);
    await converge('deaf leader');
    console.log('deaf leader: ok');
  }
  for (const member of members) {
    const doc = await call(member, 'GET', '/items/_doc/direct-deaf');
    assert.deepEqual(doc.body._source, deaf, 'a write held by every member was dropped');
  }

  await round('killed leader', async control => {
    const old = await leader();
    await kill(old);
    await leader(others(old));
    await progress(control, 'killed leader');
  });

  await round('lost quorum', async control => {
    const lead = await leader();
    const [first, second] = [lead, follower(lead)];
    await Promise.all([kill(first), kill(second)]);
    const last = members.find(member => member !== first && member !== second);
    const before = control.ack ?? 0;
    await delay(3000);
    const lonely = await call(last, 'PUT', '/items/_doc/direct-minority', {n: ++serial});
    model.set('direct-minority', {row: null, maybe: null});
    assert.notEqual(classify(lonely, 'minority write'), 'ack', 'one member of three acknowledged a write');
    // Requests in flight at the kill may have been acknowledged just before it.
    assert.ok((control.ack ?? 0) <= before + 4, 'writes were acknowledged without a majority');
    await start(first);
    await start(second);
    await progress(control, 'lost quorum');
  });

  await round('all members killed', async control => {
    await Promise.all(members.map(kill));
    for (const member of members) await start(member);
    await progress(control, 'all members killed');
  });

  // A member that misses more than the retained log adopts the leader's state.
  let late;
  await round('state transfer', async control => {
    late = follower(await leader());
    await kill(late);
    await progress(control, 'state transfer', 20);
  });
  assert.equal((await status(late)).adopted, 1, 'the returning member replayed a log that should be gone');

  // Killing it at arbitrary moments of the transfer and the replacement
  // must leave the old state or the new one, never a mix.
  await round('interrupted transfer', async control => {
    const victim = follower(await leader());
    await kill(victim);
    await progress(control, 'interrupted transfer', 20);
    for (let attempt = 0; attempt < 6; attempt++) {
      await start(victim);
      await delay(Math.random() * 600);
      await kill(victim);
    }
  });

  for (let extra = 0; extra < 3; extra++) {
    await round(`random fault ${extra + 1}`, async control => {
      const victim = Math.floor(Math.random() * SIZE);
      if (Math.random() < 0.5) {
        await kill(victim);
        await delay(1000 + Math.random() * 3000);
        await start(victim);
      } else {
        isolate(victim, true, ['both', 'in', 'out'][Math.floor(Math.random() * 3)]);
        await delay(1000 + Math.random() * 5000);
        isolate(victim, false);
      }
      await progress(control, 'random fault');
    });
  }
  assert.ok(totals.ack >= 50 && totals.refused > 0 && adopters.size >= 1, `too little coverage ${JSON.stringify(totals)}, ${adopters.size} state transfers`);
  console.log(`Cluster partition probe passed: ${totals.ack} acknowledged, ${totals.refused} refused and ${totals.uncertain} uncertain writes over ${model.size} IDs on ${SIZE} members, ${adopters.size} member processes adopted a peer's state`);
} catch (error) {
  for (const member of members) {
    if (running[member]?.notes) console.error(`member ${member} stderr: ${running[member].notes}`);
  }
  throw error;
} finally {
  for (const member of members) if (running[member]) await kill(member);
  for (const child of children) child.kill('SIGKILL');
  for (const row of links) for (const link of row) link?.server.close();
  for (const row of links) for (const link of row) if (link) for (const socket of [...link.sockets]) socket.destroy();
  rmSync(root, {recursive: true, force: true});
}
