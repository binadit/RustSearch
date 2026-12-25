// Unix. Move a local write group from one binary to another and back, one
// member at a time under concurrent writes, with the leader last. Starts
// only its own processes on fresh loopback data.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {chmodSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';

const [before, after, ...extra] = process.argv.slice(2);
assert.ok(after && extra.length === 0 && process.platform !== 'win32',
  'Usage: node benchmarks/cluster-upgrade.mjs OLD_BINARY NEW_BINARY (Unix only)');
const deadline = performance.now() + 300000;
function remaining(ms) {
  const available = Math.floor(deadline - performance.now());
  assert.ok(available > 0, 'overall deadline exceeded');
  return Math.min(ms, available);
}

const root = mkdtempSync(join(tmpdir(), 'rustsearch-upgrade-'));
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
    secret: 'disposable upgrade probe secret, never reused',
    members: members.map(address), ...(join ? {join: true} : {})
  }), {mode: 0o600});
  chmodSync(node.file, 0o600);
}
async function start(node, wait = true) {
  const child = spawn(resolve(node.binary), ['--data', node.dir, '--bind', `127.0.0.1:${node.http}`, '--cluster', node.file],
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

try {
  const group = [await define(1), await define(2), await define(3)];
  for (const node of group) {
    node.binary = before;
    configure(node, group, false);
  }
  for (const node of group) await start(node);
  let lead = await converged(group, 'start');
  assert.equal((await call(lead, 'PUT', '/items', {mappings: {properties: {n: {type: 'long'}, label: {type: 'text'}}}})).status, 200);
  const writers = [writer(), writer(), writer()];
  await progress(20, 'warm-up');
  const mixed = {old: 0, new: 0};
  for (const [binary, label] of [[after, 'upgrade'], [before, 'downgrade'], [after, 'second upgrade']]) {
    lead = await agreed(group, label);
    for (const node of [...group.filter(node => node !== lead), lead]) {
      // Stopped without a chance to finish, as in a crash.
      await kill(node);
      // Enough entries that the member returns behind the retained log.
      await progress(30, `${label} without member ${node.id}`);
      node.binary = binary;
      await start(node);
      const now = await agreed(group, `${label} of member ${node.id}`);
      if (group.some(other => other.binary !== now.binary)) mixed[now.binary === before ? 'old' : 'new']++;
      await progress(20, `${label} with both versions`);
    }
  }
  writing = false;
  await Promise.all(writers);
  await converged(group, 'end');
  const documents = await verify(group, 'end');
  assert.ok(totals.acknowledged >= 450);
  assert.ok(mixed.old > 0 && mixed.new > 0, 'each version led a mixed group');
  console.log(`Upgrade checks passed: three members moved to the new binary, back and forward again, one at a time; ${totals.acknowledged} acknowledged, `
    + `${totals.refused} refused and ${totals.uncertain} uncertain writes, ${documents} documents equal on all members, a mixed group was led by the old binary ${mixed.old} times and by the new one ${mixed.new} times`);
} finally {
  for (const child of children) child.kill('SIGKILL');
}
