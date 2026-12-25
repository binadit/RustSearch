// Unix. Restore a frozen rs2 snapshot onto an empty local write group and
// measure it. Starts only its own children on fresh loopback data with
// synthetic documents. No existing server or data directory is accepted.
import assert from 'node:assert/strict';
import {spawn, spawnSync} from 'node:child_process';
import {chmodSync, copyFileSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync} from 'node:fs';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';
import {fileURLToPath} from 'node:url';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32',
  'Usage: node benchmarks/cluster-restore.mjs BINARY (Unix only)');
const deadline = performance.now() + 240000;
function remaining(ms) {
  const available = Math.floor(deadline - performance.now());
  assert.ok(available > 0, 'overall deadline exceeded');
  return Math.min(ms, available);
}

const root = mkdtempSync(join(tmpdir(), 'rustsearch-cluster-restore-'));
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

async function start(args) {
  const child = spawn(resolve(binary), args, {stdio: ['ignore', 'pipe', 'pipe']});
  children.add(child);
  const stopped = new Promise(done => child.once('close', (code, signal) => {
    children.delete(child);
    done({code, signal});
  }));
  let notes = '';
  child.stderr.setEncoding('utf8').on('data', text => { notes = (notes + text).slice(-2000); });
  const lines = createInterface({input: child.stdout});
  const greeting = await Promise.race([
    lines[Symbol.asyncIterator]().next().then(line => line.value),
    delay(remaining(60000)).then(() => undefined)
  ]);
  lines.close();
  const port = /^RustSearch listening on http:\/\/127\.0\.0\.1:(\d+)$/.exec(greeting ?? '')?.[1];
  if (!port) {
    child.kill('SIGKILL');
    assert.fail('server did not start: ' + notes);
  }
  async function call(method, path, body, expected = [200, 201]) {
    const bulk = typeof body === 'string';
    const response = await fetch(`http://127.0.0.1:${port}${path}`, {
      method, body: body === undefined ? undefined : bulk ? body : JSON.stringify(body),
      redirect: 'error', signal: AbortSignal.timeout(remaining(30000)),
      headers: {'content-type': bulk ? 'application/x-ndjson' : 'application/json'}
    });
    const text = await response.text();
    assert.ok(expected.includes(response.status), `${method} ${path} returned ${response.status} ${text.slice(0, 200)}`);
    return {status: response.status, body: text ? JSON.parse(text) : null};
  }
  async function stop(signal = 'SIGINT') {
    if (child.exitCode === null && child.signalCode === null) child.kill(signal);
    return stopped;
  }
  return {call, stop, port: Number(port)};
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

const INDEXES = {
  items: {mapping: {title: {type: 'text'}, units: {type: 'long'}, active: {type: 'boolean'}}, order: 'units', count: 1500},
  notes: {mapping: {label: {type: 'keyword'}, n: {type: 'long'}}, order: 'n', count: 300}
};
const source = (index, i) => index === 'items'
  ? {title: `Synthetic item ${i}`, units: i, active: i % 3 === 0}
  : {label: `note-${i % 7}`, n: i};
const bulk = rows => rows.map(([meta, doc]) => JSON.stringify({index: meta}) + '\n' + JSON.stringify(doc) + '\n').join('');
function accepted(reply) {
  assert.equal(reply.body.errors, false, JSON.stringify(reply.body).slice(0, 300));
}

// Every document a server holds, with its version, through public reads only.
async function contents(call, index) {
  const found = new Map();
  let after;
  for (;;) {
    const page = (await call('POST', `/${index}/_search`, {
      size: 250, query: {match_all: {}}, sort: [{[INDEXES[index].order]: 'asc'}, {_id: 'asc'}],
      ...(after ? {search_after: after} : {})
    })).body.hits.hits;
    if (page.length === 0) break;
    after = page.at(-1).sort;
    const {docs} = (await call('POST', `/${index}/_mget`, {ids: page.map(hit => hit._id)})).body;
    for (const doc of docs) {
      assert.equal(doc.found, true);
      found.set(doc._id, {source: doc._source, version: doc._version});
    }
  }
  return found;
}

try {
  // 1. A standalone writer with two explicit indexes.
  const origin = join(root, 'origin'), feed = join(root, 'feed'), backup = join(root, 'backup.rsnap');
  let writer = await start(['--data', origin, '--bind', '127.0.0.1:0']);
  for (const [index, {mapping, count}] of Object.entries(INDEXES)) {
    await writer.call('PUT', `/${index}`, {mappings: {properties: mapping}});
    for (let at = 0; at < count; at += 250) {
      const rows = [];
      for (let i = at; i < Math.min(count, at + 250); i++) rows.push([{_id: `${index}-${i}`}, source(index, i)]);
      accepted(await writer.call('POST', `/${index}/_bulk`, bulk(rows)));
    }
  }
  await writer.call('PUT', '/items/_doc/items-7', {...source('items', 7), title: 'Second revision'});
  await writer.call('PUT', '/items/_doc/items-9?version=88&version_type=external', source('items', 9));
  await writer.call('DELETE', '/items/_doc/items-11');
  await writer.call('DELETE', '/notes/_doc/notes-5');
  const checkpoint = {};
  for (const index of Object.keys(INDEXES)) checkpoint[index] = await contents(writer.call, index);
  assert.equal(checkpoint.items.size, 1499);
  assert.equal(checkpoint.items.get('items-9').version, 88);
  assert.equal(checkpoint.items.get('items-7').version, 2);
  assert.equal((await writer.stop()).code, 0);

  // 2. Publish and freeze one snapshot. Three later writes fall outside it.
  spawnSync('mkdir', [feed]);
  writer = await start(['--data', origin, '--bind', '127.0.0.1:0', '--publish', feed]);
  copyFileSync(join(feed, 'current.rsnap'), backup);
  await writer.call('PUT', '/items/_doc/items-20', {...source('items', 20), title: 'Changed after the snapshot'});
  await writer.call('DELETE', '/items/_doc/items-21');
  await writer.call('PUT', '/items/_create/items-late', {title: 'Inserted after the snapshot', units: 999999, active: true});
  await writer.stop();

  // 3. Restore offline, then copy into an empty group of three.
  const began = performance.now();
  const staging = join(root, 'staging');
  const restored = spawnSync(resolve(binary), ['--data', staging, '--restore', backup], {encoding: 'utf8', timeout: remaining(60000)});
  assert.equal(restored.status, 0, restored.stderr);
  const reader = await start(['--data', staging, '--bind', '127.0.0.1:0']);
  const offline = performance.now();

  const ids = [1, 2, 3], http = [], peer = [];
  for (const _ of ids) {
    http.push(await freePort());
    peer.push(await freePort());
  }
  const memberFile = id => join(root, `member-${id}.json`);
  for (const id of ids) {
    writeFileSync(memberFile(id), JSON.stringify({
      group: 'feedfacefeedfacefeedfacefeedface', id,
      secret: 'disposable restore drill secret, never reused',
      members: ids.map(other => ({id: other, peer: `127.0.0.1:${peer[other - 1]}`, http: `127.0.0.1:${http[other - 1]}`}))
    }), {mode: 0o600});
    chmodSync(memberFile(id), 0o600);
  }
  const startMember = id => start(['--data', join(root, `member-${id}`), '--bind', `127.0.0.1:${http[id - 1]}`, '--cluster', memberFile(id)]);
  const group = [];
  for (const id of ids) group.push(await startMember(id));
  const status = async member => (await member.call('GET', '/_rustsearch/replication')).body;
  async function settled() {
    const until = performance.now() + remaining(60000);
    for (;;) {
      const states = await Promise.all(group.map(status));
      const leaders = states.filter(state => state.role === 'leader');
      if (leaders.length === 1 && states.every(state => state.error === false && state.leader === states[0].leader
        && state.applied === state.last && state.last === states[0].last)) {
        return group[states.findIndex(state => state.role === 'leader')];
      }
      assert.ok(performance.now() < until, 'group did not settle ' + JSON.stringify(states));
      await delay(50);
    }
  }
  let lead = await settled();
  const formed = performance.now();
  let copied = 0;
  for (const index of Object.keys(INDEXES)) {
    const mapping = (await reader.call('GET', `/${index}/_mapping`)).body[index].mappings;
    await lead.call('PUT', `/${index}`, {mappings: mapping});
    const rows = [...(await contents(reader.call, index))];
    for (let at = 0; at < rows.length; at += 250) {
      const batch = rows.slice(at, at + 250)
        .map(([id, row]) => [{_id: id, version: row.version, version_type: 'external'}, row.source]);
      accepted(await lead.call('POST', `/${index}/_bulk`, bulk(batch)));
      copied += batch.length;
    }
  }
  lead = await settled();
  const finished = performance.now();
  await reader.stop();

  // 4. Every member holds exactly the snapshot: not the three later writes.
  async function verify(expected, label) {
    for (const [at, member] of group.entries()) {
      for (const index of Object.keys(INDEXES)) {
        const actual = await contents(member.call, index);
        assert.equal((await member.call('GET', `/${index}/_count`)).body.count, expected[index].size, `${label}: count of ${index} on member ${at + 1}`);
        assert.deepEqual([...actual].sort(), [...expected[index]].sort(), `${label}: ${index} on member ${at + 1}`);
      }
    }
  }
  await verify(checkpoint, 'restored');
  assert.equal(checkpoint.items.get('items-20').source.title, 'Synthetic item 20');
  assert.ok(checkpoint.items.has('items-21') && !checkpoint.items.has('items-late') && !checkpoint.items.has('items-11'));

  // 5. Replay the lost writes with fresh guards, then lose and return a member.
  const fresh = (await lead.call('GET', '/items/_doc/items-20')).body;
  const guard = `if_seq_no=${fresh._seq_no}&if_primary_term=${fresh._primary_term}`;
  const changed = {...source('items', 20), title: 'Changed after the snapshot'};
  const replayed = (await lead.call('PUT', `/items/_doc/items-20?${guard}`, changed)).body;
  await lead.call('PUT', `/items/_doc/items-20?${guard}`, changed, [409]);
  await lead.call('DELETE', '/items/_doc/items-21');
  const late = {title: 'Inserted after the snapshot', units: 999999, active: true};
  await lead.call('PUT', '/items/_create/items-late', late);
  await lead.call('PUT', '/items/_create/items-late', late, [409]);
  const reconciled = {items: new Map(checkpoint.items), notes: checkpoint.notes};
  reconciled.items.set('items-20', {source: changed, version: replayed._version});
  reconciled.items.delete('items-21');
  reconciled.items.set('items-late', {source: late, version: 1});
  await settled();
  await verify(reconciled, 'reconciled');
  const victim = group.findIndex(member => member !== lead);
  await group[victim].stop('SIGKILL');
  group[victim] = await startMember(victim + 1);
  await settled();
  await verify(reconciled, 'after member loss');

  // 6. The origin goes on and publishes a second snapshot. The group
  // follows with the differences only. The three replayed writes are
  // already there, with the same versions.
  writer = await start(['--data', origin, '--bind', '127.0.0.1:0', '--publish', feed]);
  const edits = [];
  for (let i = 100; i < 160; i++) edits.push([{_id: `items-${i}`}, {...source('items', i), title: `Later item ${i}`}]);
  for (let i = 0; i < 20; i++) edits.push([{_id: `items-new-${i}`}, source('items', 5000 + i)]);
  accepted(await writer.call('POST', '/items/_bulk', bulk(edits)));
  for (let i = 200; i < 210; i++) await writer.call('DELETE', `/items/_doc/items-${i}`);
  await writer.call('PUT', '/notes/_doc/last', source('notes', 9999));
  const newer = join(root, 'newer.rsnap');
  while (!readFileSync(join(feed, 'current.rsnap'), 'utf8').includes('"last"')) await delay(Math.min(200, remaining(60000)));
  copyFileSync(join(feed, 'current.rsnap'), newer);
  const ahead = {};
  for (const index of Object.keys(INDEXES)) ahead[index] = await contents(writer.call, index);
  await writer.stop();
  lead = await settled();
  const tool = fileURLToPath(new URL('../tools/advance-rs2.mjs', import.meta.url));
  const before = performance.now();
  const run = spawnSync(process.execPath, [tool, backup, newer, String(lead.port), '--apply'],
    {encoding: 'utf8', timeout: remaining(120000), env: {...process.env, RUSTSEARCH_TOKEN: undefined}});
  assert.equal(run.status, 0, run.stderr);
  const advanced = performance.now() - before;
  const report = JSON.parse(run.stdout);
  assert.deepEqual([report.written, report.deleted, report.already, report.verified], [81, 10, 3, ahead.items.size + ahead.notes.size]);
  await settled();
  await verify(ahead, 'advanced');

  const ms = value => Math.round(value);
  console.log(JSON.stringify({
    snapshot_bytes: statSync(backup).size, restored_documents: copied, members: ids.length,
    offline_restore_ms: ms(offline - began), group_start_ms: ms(formed - offline), copy_and_confirm_ms: ms(finished - formed),
    total_ms: ms(finished - began), acknowledged_writes_outside_snapshot: 3, advance_ms: ms(advanced)
  }));
  console.log(`Restore onto an empty write group passed: ${copied} documents with versions on ${ids.length} members, 3 later writes absent and then reconciled, 91 differences of a second snapshot applied`);
} finally {
  for (const child of children) child.kill('SIGKILL');
  rmSync(root, {recursive: true, force: true});
}
