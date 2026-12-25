// Unix. Replace members of a local write group under concurrent writes:
// a follower that is lost with its directory, and a leader that returns
// after it was removed. Starts only its own processes on fresh loopback
// data. No existing server or data directory is accepted.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {chmodSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32',
  'Usage: node benchmarks/cluster-replace.mjs BINARY (Unix only)');
const deadline = performance.now() + 300000;
function remaining(ms) {
  const available = Math.floor(deadline - performance.now());
  assert.ok(available > 0, 'overall deadline exceeded');
  return Math.min(ms, available);
}

const root = mkdtempSync(join(tmpdir(), 'rustsearch-replace-'));
const children = new Set();
// An error outside the main block must not leave a child or a directory.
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

// Every member that ever existed, by its identity.
const nodes = new Map();
async function define(id) {
  const node = {id, http: await freePort(), peer: await freePort(), dir: join(root, `data-${id}`),
    file: join(root, `member-${id}.json`), child: null, stopped: null, stderr: ''};
  nodes.set(id, node);
  return node;
}
const address = node => ({id: node.id, peer: `127.0.0.1:${node.peer}`, http: `127.0.0.1:${node.http}`});
function configure(node, members, join) {
  writeFileSync(node.file, JSON.stringify({
    group: 'c0ffee00c0ffee00c0ffee00c0ffee00', id: node.id, retain: 8,
    secret: 'disposable replacement probe secret, never reused',
    members: members.map(address), ...(join ? {join: true} : {})
  }), {mode: 0o600});
  chmodSync(node.file, 0o600);
}
async function start(node, wait = true) {
  const child = spawn(resolve(binary), ['--data', node.dir, '--bind', `127.0.0.1:${node.http}`, '--cluster', node.file],
    {stdio: ['ignore', 'pipe', 'pipe']});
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
  const ready = lines[Symbol.asyncIterator]().next().then(line => line.value);
  if (!wait) return;
  const greeting = await Promise.race([ready, node.stopped, delay(remaining(30000))]);
  lines.close();
  assert.match(greeting ?? '', /^RustSearch listening on /, `member ${node.id} did not start: ${node.stderr}`);
}
async function kill(node) {
  if (!node.child) return;
  node.child.kill('SIGKILL');
  await node.stopped;
}

async function call(node, method, path, body) {
  // Outside the try, so that the overall deadline ends the run instead of
  // looking like a member that does not answer.
  const limit = remaining(15000);
  try {
    const response = await fetch(`http://127.0.0.1:${node.http}${path}`, {
      method, body: body === undefined ? undefined : JSON.stringify(body), redirect: 'error',
      signal: AbortSignal.timeout(limit), headers: {'content-type': 'application/json'}
    });
    const text = await response.text();
    return {status: response.status, body: text ? JSON.parse(text) : null};
  } catch (error) {
    return {status: 0, refused: error.cause?.code === 'ECONNREFUSED', body: null};
  }
}
const status = async node => (await call(node, 'GET', '/_rustsearch/replication')).body;
const live = () => [...nodes.values()].filter(node => node.child);

// One leader that every given member names. At rest, also with everything
// applied on each of them.
// `roster` lists the members the group must name, when some are down.
const agreed = (expected, label, roster) => converged(expected, label, false, roster);
async function converged(expected, label, rest = true, roster = expected) {
  const until = performance.now() + remaining(60000);
  let states = [];
  for (;;) {
    states = await Promise.all(expected.map(status));
    const leaders = states.filter(state => state?.role === 'leader');
    const ids = roster.map(node => node.id).sort((a, b) => a - b);
    if (leaders.length === 1 && states.every(state => state && state.error === false && state.voter === true
      && state.leader === states[0].leader && (!rest || (state.applied === state.last && state.last === leaders[0].last))
      && JSON.stringify(state.members.map(member => member.id)) === JSON.stringify(ids))) {
      return expected[states.findIndex(state => state.role === 'leader')];
    }
    assert.ok(performance.now() < until, `${label}: members did not converge ${JSON.stringify(states)}`);
    await delay(100);
  }
}

// Writers. Each attempt uses a new ID, so its outcome can be judged alone.
const model = new Map();
const totals = {acknowledged: 0, refused: 0, uncertain: 0};
let serial = 0, writing = true, target = null;
async function writer() {
  while (writing) {
    const node = target && target.child ? target : live()[Math.floor(Math.random() * live().length)];
    if (!node) { await delay(50); continue; }
    const id = `w${serial++}`;
    const source = {n: serial, label: `row ${serial}`};
    const reply = await call(node, 'PUT', `/items/_doc/${id}`, source);
    const kind = reply.body?.error?.type;
    if (reply.status === 201) {
      model.set(id, {outcome: 'acknowledged', source, version: reply.body._version, seq: reply.body._seq_no, term: reply.body._primary_term});
      totals.acknowledged++;
    } else if (reply.refused || reply.status === 429 || (reply.status === 503 && ['cluster_not_leader', 'cluster_write_pending'].includes(kind))) {
      model.set(id, {outcome: 'refused'});
      totals.refused++;
      // Follow the leader the member names, or try another one.
      const state = await status(node);
      target = [...nodes.values()].find(other => other.child && state?.leader === `http://127.0.0.1:${other.http}`) ?? null;
      await delay(20);
    } else {
      // No answer, or one that leaves the write open. Either all members
      // hold it or none.
      assert.ok(reply.status === 0 || (reply.status === 500 && kind === 'publication_uncertain')
        || (reply.status === 404 && kind === 'index_not_found_exception'), `unexpected answer ${JSON.stringify(reply)}`);
      model.set(id, {outcome: 'uncertain', source});
      totals.uncertain++;
      target = null;
      await delay(20);
    }
  }
}
async function progress(count, label) {
  const before = totals.acknowledged;
  const until = performance.now() + remaining(60000);
  while (totals.acknowledged < before + count) {
    assert.ok(performance.now() < until, `${label}: writes stopped`);
    await delay(50);
  }
}
async function change(lead, body, label) {
  const until = performance.now() + remaining(60000);
  for (;;) {
    const reply = await call(lead, 'POST', '/_rustsearch/cluster/members', body);
    if (reply.status === 200) return;
    // Writers keep the log busy. A pending change is offered again.
    assert.ok(reply.status === 503 || reply.status === 500 || reply.status === 429, `${label}: ${JSON.stringify(reply)}`);
    assert.ok(performance.now() < until, `${label}: change was not accepted`);
    await delay(100);
    const state = await status(lead);
    lead = live().find(node => state?.leader === `http://127.0.0.1:${node.http}`) ?? lead;
  }
}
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
async function verify(expected, label) {
  const copies = [];
  for (const node of expected) {
    copies.push(await contents(node));
  }
  for (const [at, copy] of copies.entries()) {
    assert.deepEqual([...copy].sort(), [...copies[0]].sort(), `${label}: member ${expected[at].id} differs from member ${expected[0].id}`);
  }
  let landed = 0;
  for (const [id, entry] of model) {
    const stored = copies[0].get(id);
    if (entry.outcome === 'acknowledged') {
      assert.deepEqual(stored, {source: entry.source, version: entry.version, seq: entry.seq, term: entry.term}, `${label}: acknowledged ${id}`);
    } else if (entry.outcome === 'refused') {
      assert.equal(stored, undefined, `${label}: refused write ${id} was applied`);
    } else if (stored) {
      assert.deepEqual(stored.source, entry.source);
      landed++;
    }
  }
  assert.equal(copies[0].size, [...model.values()].filter(entry => entry.outcome === 'acknowledged').length + landed, `${label}: unknown documents`);
  return copies[0].size;
}

let zombie = null;
try {
  const founders = [await define(1), await define(2), await define(3)];
  for (const node of founders) configure(node, founders, false);
  for (const node of founders) await start(node);
  let lead = await converged(founders, 'start');
  assert.equal((await call(lead, 'PUT', '/items', {mappings: {properties: {n: {type: 'long'}, label: {type: 'text'}}}})).status, 200);
  const writers = [writer(), writer(), writer()];
  await progress(20, 'warm-up');

  // 1. A follower is lost with its directory and replaced by member 4,
  //    which is killed at random moments while it adopts the state.
  lead = await agreed(founders, 'before the loss');
  const lost = founders.find(node => node !== lead);
  await kill(lost);
  rmSync(lost.dir, {recursive: true, force: true});
  await progress(10, 'two of three');
  await change(lead, {remove: lost.id}, 'remove the lost member');
  await progress(10, 'two of two');
  const four = await define(4);
  configure(four, [four, ...founders.filter(node => node !== lost)], true);
  lead = await agreed(founders.filter(node => node !== lost), 'after the removal');
  await change(lead, {add: address(four)}, 'add member 4');
  let interrupted = 0;
  for (let attempt = 0; attempt < 4; attempt++) {
    await start(four, false);
    await delay(Math.random() * 700);
    if (four.child) interrupted++;
    await kill(four);
  }
  await start(four);
  let current = [...founders.filter(node => node !== lost), four];
  lead = await agreed(current, 'member 4 joined');
  const joined = await status(four);
  // An earlier process of member 4 may have adopted the state before it
  // was killed. Either way its log begins at the adopted position.
  assert.ok(joined.base > 0, 'member 4 did not adopt the state of the group');
  await progress(15, 'with member 4');

  // 2. The leader stops. The other founder and member 4 elect a leader,
  //    which proves that member 4 votes. The old leader is then removed
  //    and returns with its old directory while member 5 takes its place.
  const old = lead;
  await kill(old);
  await progress(10, 'without the old leader');
  lead = await agreed(current.filter(node => node !== old), 'after the old leader stopped', current);
  await change(lead, {remove: old.id}, 'remove the old leader');
  const five = await define(5);
  current = [...current.filter(node => node !== old), five];
  configure(five, current, true);
  lead = await agreed(current.filter(node => node !== five), 'before member 5');
  await change(lead, {add: address(five)}, 'add member 5');
  await start(five);
  lead = await agreed(current, 'member 5 joined');
  const term = (await status(lead)).term;
  zombie = old;
  await start(zombie);
  await progress(25, 'next to a removed member');
  await delay(remaining(3000));
  const after = await status(lead);
  assert.deepEqual([after.role, after.term], ['leader', term], 'a removed member deposed the leader');
  const refused = await call(zombie, 'PUT', '/items/_doc/zombie', {n: -1, label: 'never'});
  assert.equal(refused.status, 503);
  assert.equal((await status(zombie)).role, 'member');
  // An identity is never used twice, and the leader cannot remove itself.
  assert.equal((await call(lead, 'POST', '/_rustsearch/cluster/members', {add: address(lost)})).status, 400);
  assert.equal((await call(lead, 'POST', '/_rustsearch/cluster/members', {remove: lead.id})).status, 400);
  await kill(zombie);

  // 3. Every member holds the same documents and revisions, and exactly
  //    the acknowledged ones. A full restart keeps the changed membership.
  writing = false;
  await Promise.all(writers);
  lead = await converged(current, 'at rest');
  const documents = await verify(current, 'after the replacements');
  for (const node of current) await kill(node);
  for (const node of current) await start(node);
  lead = await converged(current, 'after a full restart');
  assert.equal(await verify(current, 'after a full restart'), documents);
  const last = await call(lead, 'PUT', '/items/_doc/last', {n: 0, label: 'last'});
  assert.equal(last.status, 201);
  console.log(`Cluster replacement probe passed: ${totals.acknowledged} acknowledged, ${totals.refused} refused and ${totals.uncertain} uncertain writes, ` +
    `${documents} documents equal on members ${current.map(node => node.id).join(', ')}, member 4 killed ${interrupted} times while joining`);
} catch (error) {
  for (const node of nodes.values()) if (node.stderr) console.error(`member ${node.id} stderr: ${node.stderr.trim()}`);
  throw error;
} finally {
  writing = false;
  for (const child of children) child.kill('SIGKILL');
  rmSync(root, {recursive: true, force: true});
}
