// Unix. Start disposable loopback servers with fresh tokens and check the
// durable audit trail: attribution, completeness across SIGKILL, damage
// detection and redaction. No existing server or file is accepted.
import assert from 'node:assert/strict';
import {spawn, spawnSync} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {appendFileSync, chmodSync, existsSync, mkdtempSync, readFileSync, renameSync, rmSync, statSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';
import {crc32} from 'node:zlib';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32',
  'Usage: node benchmarks/audit-trail.mjs BINARY (Unix only)');
const root = mkdtempSync(join(tmpdir(), 'rustsearch-audit-'));
const token = () => randomBytes(32).toString('hex');
const tokens = {admin: token(), writer: token(), reader: token(), west: token(), unknown: token()};
const grants = join(root, 'tokens'), trail = join(root, 'audit.log'), data = join(root, 'data');
writeFileSync(grants, [
  `${tokens.admin} admin name:ops`, `${tokens.writer} read:items write:items name:loader`,
  `${tokens.reader} read:items`, `${tokens.west} filter:items:team:west name:west-desk`, ''
].join('\n'), {mode: 0o600});
chmodSync(grants, 0o600);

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
function cli(args) {
  return spawnSync(resolve(binary), args, {encoding: 'utf8', timeout: 30000});
}
async function start(file = trail, auth = grants, extra = []) {
  const child = spawn(resolve(binary), ['--data', data, '--bind', '127.0.0.1:0', '--auth-file', auth, '--audit-file', file, ...extra],
    {stdio: ['ignore', 'pipe', 'pipe']});
  children.add(child);
  const stopped = new Promise(done => child.once('close', (code, signal) => {
    children.delete(child);
    done({code, signal});
  }));
  let notes = '';
  child.stderr.setEncoding('utf8').on('data', text => { notes = (notes + text).slice(-2000); });
  const lines = createInterface({input: child.stdout});
  const greeting = await Promise.race([lines[Symbol.asyncIterator]().next().then(line => line.value), stopped.then(() => undefined)]);
  lines.close();
  const port = /^RustSearch listening on http:\/\/127\.0\.0\.1:(\d+)$/.exec(greeting ?? '')?.[1];
  async function send(bearer, method, path, body) {
    const raw = typeof body === 'string';
    const response = await fetch(`http://127.0.0.1:${port}${path}`, {
      method, body: body === undefined ? undefined : raw ? body : JSON.stringify(body),
      redirect: 'error', signal: AbortSignal.timeout(20000),
      headers: {...(bearer ? {authorization: `Bearer ${bearer}`} : {}),
        ...(body === undefined ? {} : {'content-type': raw ? 'application/x-ndjson' : 'application/json'})}
    });
    await response.arrayBuffer();
    return response.status;
  }
  async function stop(signal = 'SIGINT') {
    if (child.exitCode === null && child.signalCode === null) child.kill(signal);
    return stopped;
  }
  return {port, pid: child.pid, send, stop, notes: () => notes, stopped};
}
// Complete records of the file. A torn final line is left out.
function records() {
  return readFileSync(trail, 'utf8').split('\n').filter(line => /^[0-9a-f]{8} \{.*\}$/.test(line))
    .map(line => JSON.parse(line.slice(9)));
}
function verify(expectOk = true) {
  const result = cli(['--verify-audit', trail]);
  assert.equal(result.status === 0, expectOk, `verify-audit: ${result.stdout}${result.stderr}`);
  return expectOk ? JSON.parse(result.stdout) : null;
}

try {
  // Refused configurations.
  assert.notEqual(cli(['--data', data, '--bind', '127.0.0.1:0', '--audit-file', trail]).status, 0, 'needs --auth-file');
  const loose = join(root, 'loose.log');
  writeFileSync(loose, '', {mode: 0o644});
  chmodSync(loose, 0o644);
  for (const args of [['--audit-file', loose], ['--audit-file', root]]) {
    assert.notEqual(cli(['--data', data, '--bind', '127.0.0.1:0', '--auth-file', grants, ...args]).status, 0, args.join(' '));
  }
  for (const bad of ['admin name:', 'admin name:Ops', 'admin name:line-1', 'read:items name:a name:b', 'name:solo']) {
    const file = join(root, 'bad');
    writeFileSync(file, `${token()} ${bad}\n`, {mode: 0o600});
    chmodSync(file, 0o600);
    assert.notEqual(cli(['--data', data, '--bind', '127.0.0.1:0', '--auth-file', file]).status, 0, bad);
  }
  const twins = join(root, 'twins');
  writeFileSync(twins, `${token()} admin name:same\n${token()} monitor name:same\n`, {mode: 0o600});
  chmodSync(twins, 0o600);
  assert.notEqual(cli(['--data', data, '--bind', '127.0.0.1:0', '--auth-file', twins]).status, 0, 'duplicate name');

  // 1. Every request leaves attributable records before its response.
  let server = await start();
  assert.ok(server.port, 'server did not start: ' + server.notes());
  assert.equal(statSync(trail).mode & 0o7777, 0o600);
  const mapping = {mappings: {properties: {team: {type: 'keyword'}, note: {type: 'text'}, n: {type: 'long'}}}};
  const expected = [];
  async function act(who, method, path, body, status, target) {
    const got = await server.send(tokens[who], method, path, body);
    assert.equal(got, status, `${who} ${method} ${path}`);
    expected.push({...target, method, status});
    // The record is durable before the response is released.
    const last = records().at(-1);
    assert.deepEqual({caller: last.caller, role: last.role, method: last.method, index: last.index, action: last.action, status: last.status},
      {...target, method, status}, `${who} ${method} ${path}`);
    assert.equal(last.event, [401, 403].includes(status) ? 'denied' : 'response');
  }
  const ops = {caller: 'ops', role: 'admin'}, loader = {caller: 'loader', role: 'scoped'};
  const reader = {caller: 'line-3', role: 'scoped'}, west = {caller: 'west-desk', role: 'filter'};
  const nobody = {caller: null, role: null};
  await act('admin', 'PUT', '/items', mapping, 200, {...ops, index: 'items', action: null});
  await act('writer', 'PUT', '/items/_doc/SECRET-DOCUMENT-ID', {team: 'west', note: 'confidential walrus text', n: 1}, 201, {...loader, index: 'items', action: '_doc'});
  await act('writer', 'PUT', '/items/_doc/east-1', {team: 'east', note: 'private zebra text', n: 2}, 201, {...loader, index: 'items', action: '_doc'});
  await act('admin', 'POST', '/items/_refresh', undefined, 200, {...ops, index: 'items', action: '_refresh'});
  await act('reader', 'POST', '/items/_search', {query: {match: {note: 'hiddenqueryword'}}}, 200, {...reader, index: 'items', action: '_search'});
  await act('reader', 'GET', '/items/_doc/SECRET-DOCUMENT-ID', undefined, 200, {...reader, index: 'items', action: '_doc'});
  await act('reader', 'GET', '/items/_doc/absent-id', undefined, 404, {...reader, index: 'items', action: '_doc'});
  await act('reader', 'PUT', '/items/_doc/denied-id', {n: 3}, 403, {...reader, index: 'items', action: '_doc'});
  await act('reader', 'GET', '/_cat/indices?format=json&privateparam=1', undefined, 403, {...reader, index: null, action: '_cat'});
  await act('west', 'POST', '/items/_count', {query: {match: {note: 'walrus'}}}, 200, {...west, index: 'items', action: '_count'});
  await act('west', 'GET', '/items/_doc/east-1', undefined, 404, {...west, index: 'items', action: '_doc'});
  await act('unknown', 'GET', '/items/_count', undefined, 401, {...nobody, index: 'items', action: '_count'});
  await act(null, 'GET', '/items/_search', undefined, 401, {...nobody, index: 'items', action: '_search'});
  await act('admin', 'GET', '/_rustsearch/replication', undefined, 200, {...ops, index: null, action: '_rustsearch'});
  await act('reader', 'POST', '/items/_search', '{"query":', 400, {...reader, index: 'items', action: '_search'});
  // Any status is fine here. Only the unusual name must stay out of the file.
  await server.send(tokens.admin, 'GET', '/Weird%20Name/_search');
  assert.equal(records().at(-1).index, null);

  // 2. Under concurrent load each response has its own pair of records.
  const before = records().length;
  const burst = [];
  for (let i = 0; i < 120; i++) {
    burst.push(i % 3 === 0 ? server.send(tokens.writer, 'PUT', `/items/_doc/burst-${i}`, {team: 'west', n: i})
      : i % 3 === 1 ? server.send(tokens.reader, 'GET', '/items/_count') : server.send(tokens.west, 'GET', '/items/_search'));
  }
  const statuses = await Promise.all(burst);
  // Admission control may turn concurrent writes away. That is recorded too.
  assert.ok(statuses.every(status => [200, 201, 429].includes(status)), statuses.join());
  const created = statuses.filter(status => status === 201).length;
  assert.ok(created > 0);
  const added = records().slice(before);
  assert.equal(added.filter(record => record.event === 'request').length, 120);
  assert.equal(added.filter(record => record.event === 'response').length, 120);
  assert.equal(added.filter(record => record.event === 'response' && record.caller === 'loader' && record.status === 201).length, created);
  assert.equal(added.filter(record => record.status === 429).length, statuses.filter(status => status === 429).length);

  // 3. SIGKILL under load: restart continues the chain and nothing answered is missing.
  let answered = 0;
  const flood = (async () => {
    for (let i = 0; ; i++) {
      try {
        const status = await server.send(tokens.writer, 'PUT', `/items/_doc/flood-${i}`, {team: 'east', n: i});
        if (status !== 201) break;
        answered++;
      } catch { break; }
    }
  })();
  await delay(1500);
  // A busy machine needs longer before the kill interrupts a running flood.
  for (let waited = 0; answered <= 3 && waited < 60000; waited += 50) await delay(50);
  const exit = await server.stop('SIGKILL');
  assert.equal(exit.signal, 'SIGKILL');
  await flood;
  assert.ok(answered > 3, 'the flood did not run');
  const afterKill = records();
  const floodResponses = afterKill.filter(record => record.event === 'response' && record.caller === 'loader' && record.status === 201).length - 2 - created;
  assert.ok(floodResponses >= answered, `${answered} answered writes but ${floodResponses} recorded`);
  // A crash can also tear the last line. Leave a torn one and restart.
  appendFileSync(trail, '0badc0de {"seq":999,"event":"resp');
  const torn = readFileSync(trail, 'utf8').split('\n').at(-1).length;
  verify();
  server = await start();
  assert.ok(server.port, 'server did not restart on a torn trail: ' + server.notes());
  assert.equal(await server.send(tokens.reader, 'GET', '/items/_count'), 200);
  assert.equal((await server.stop()).code, 0);
  const report = verify();
  const all = records();
  assert.equal(report.records, all.length);
  assert.equal(report.last_seq, all.at(-1).seq);
  assert.equal(report.torn, 1);
  assert.deepEqual(all.map(record => record.seq), all.map((_, at) => at + 1));
  const starts = all.filter(record => record.event === 'start');
  assert.deepEqual(starts.map(record => record.torn), [0, torn]);
  // Every response and denial fits the request that opened it.
  const opened = new Map(all.filter(record => record.event === 'request').map(record => [record.seq, record]));
  for (const record of all.filter(record => record.event === 'response')) {
    const request = opened.get(record.request);
    assert.ok(request && request.seq < record.seq, `response ${record.seq} has no request`);
    assert.deepEqual([request.caller, request.role, request.method, request.index, request.action],
      [record.caller, record.role, record.method, record.index, record.action]);
    opened.delete(record.request);
  }
  assert.ok(opened.size <= 64, `${opened.size} requests never got a response record`);
  for (const want of expected) {
    assert.ok(all.some(record => ['caller', 'role', 'method', 'index', 'action', 'status'].every(key => record[key] === want[key])), JSON.stringify(want));
  }

  // 4. Nothing private reaches the file.
  const text = readFileSync(trail, 'utf8');
  for (const secret of [...Object.values(tokens), 'SECRET-DOCUMENT-ID', 'absent-id', 'denied-id', 'east-1', 'burst-', 'flood-', 'walrus', 'zebra',
    'confidential', 'hiddenqueryword', 'privateparam', 'format=json', 'Weird', 'Bearer', 'mappings']) {
    assert.ok(!text.includes(secret), `the trail contains ${secret}`);
  }
  const keys = new Set(all.flatMap(record => Object.keys(record)));
  assert.deepEqual([...keys].sort(), ['action', 'caller', 'event', 'index', 'method', 'request', 'role', 'seq', 'status', 'torn', 'unix_ms', 'version'].sort());

  // 5. Damage is detected offline and stops the next start. Nothing is repaired.
  const pristine = readFileSync(trail);
  const lines = text.split('\n');
  const damages = {
    'changed status': text.replace('"status":201', '"status":200'),
    'changed caller': text.replace('"caller":"loader"', '"caller":"ops"   '),
    'removed record': [...lines.slice(0, 5), ...lines.slice(6)].join('\n'),
    'swapped records': [...lines.slice(0, 5), lines[6], lines[5], ...lines.slice(7)].join('\n'),
    'inserted record': [...lines.slice(0, 5), lines[5], ...lines.slice(5)].join('\n'),
    'torn line in the middle': [...lines.slice(0, 5), lines[5].slice(0, 20), ...lines.slice(6)].join('\n'),
    'foreign text': 'not a trail\n' + text
  };
  for (const [name, damaged] of Object.entries(damages)) {
    assert.notEqual(damaged, text, name);
    writeFileSync(trail, damaged);
    verify(false);
    const refused = await start();
    assert.equal(refused.port, undefined, `started on a trail with a ${name}`);
    await refused.stopped;
    assert.equal(readFileSync(trail, 'utf8'), damaged, `the damaged trail was modified (${name})`);
  }
  writeFileSync(trail, pristine);
  verify();

  // A moved file is closed and the next one names its end, under load.
  const rotated = join(root, 'rotated.log'), parts = [0, 1, 2].map(n => join(root, `rotated-${n}.log`));
  let mover = await start(rotated), moving = true, sent = 0;
  const senders = Array.from({length: 4}, async (_, at) => {
    for (let n = 0; moving; n++) {
      assert.ok([200, 201].includes(await mover.send(tokens.writer, 'PUT', `/items/_doc/moved-${at}-${n}`, {n})));
      sent++;
    }
  });
  for (const part of parts) {
    await delay(300);
    renameSync(rotated, part);
    process.kill(mover.pid, 'SIGHUP');
    for (let round = 0; !existsSync(rotated); round++) {
      assert.ok(round < 200, mover.notes());
      await delay(50);
    }
  }
  await delay(300);
  moving = false;
  await Promise.all(senders);
  assert.equal((await mover.stop()).code, 0);
  let end = null;
  const asked = new Set(), replies = [];
  for (const file of [...parts, rotated]) {
    const result = cli(['--verify-audit', file]);
    assert.equal(result.status, 0, result.stderr);
    const report = JSON.parse(result.stdout);
    assert.deepEqual([report.follows, report.closed], [end, file !== rotated]);
    end = report.end;
    for (const line of readFileSync(file, 'utf8').trim().split('\n')) {
      const record = JSON.parse(line.slice(9));
      if (record.event === 'request') asked.add(record.seq);
      if (record.event === 'response') replies.push(record.request);
    }
  }
  assert.deepEqual([asked.size, replies.length, new Set(replies).size], [sent, sent, sent]);
  assert.ok(replies.every(seq => asked.has(seq)));
  assert.equal((await start(parts[0])).port, undefined, 'continued a closed file');

  // 6. A signed trail also detects an attacker who recomputes the checksums.
  const key = join(root, 'audit.key'), signed = join(root, 'signed.log');
  const made = cli(['--create-audit-key', key]);
  assert.equal(made.status, 0, made.stderr);
  const publicKey = JSON.parse(made.stdout).public_key;
  assert.match(publicKey, /^[0-9a-f]{64}$/);
  assert.equal(statSync(key).mode & 0o7777, 0o600);
  const seed = readFileSync(key, 'utf8').trim();
  assert.notEqual(cli(['--create-audit-key', key]).status, 0, 'an existing key was replaced');
  assert.equal(readFileSync(key, 'utf8').trim(), seed);
  assert.notEqual(cli(['--data', data, '--bind', '127.0.0.1:0', '--auth-file', grants, '--audit-key', key]).status, 0, 'needs --audit-file');
  const check = (...options) => cli(['--verify-audit', signed, ...options]);
  const signing = ['--audit-key', key];
  let checkpoint;
  for (let round = 0; round < 2; round++) {
    server = await start(signed, grants, signing);
    assert.ok(server.port, 'server did not start with a key: ' + server.notes());
    assert.equal(await server.send(tokens.writer, 'PUT', `/items/_doc/signed-${round}`, {n: round}), 201);
    assert.equal(await server.send(tokens.reader, 'GET', '/items/_count'), 200);
    assert.equal(await server.send(tokens.reader, 'DELETE', '/items'), 403);
    assert.equal((await server.stop()).code, 0);
    const result = check('--audit-public-key', publicKey, ...(checkpoint ? ['--audit-checkpoint', checkpoint] : []));
    assert.equal(result.status, 0, result.stderr);
    const found = JSON.parse(result.stdout);
    assert.deepEqual([found.records, found.signatures], [6 * (round + 1), 'valid']);
    checkpoint ??= found.checkpoint;
  }
  assert.equal(JSON.parse(check().stdout).signatures, 'unchecked');
  const honest = readFileSync(signed, 'utf8');
  assert.ok(!honest.includes(seed));
  // Rebuild every checksum, as someone with write access to the file can.
  const rebuild = rows => {
    let previous = 0;
    return rows.map(row => {
      const [, body, rest] = /^[0-9a-f]{8} (\{.*\})(.*)$/.exec(row);
      const bytes = Buffer.alloc(4);
      bytes.writeUInt32BE(previous);
      previous = crc32(body, crc32(bytes));
      return previous.toString(16).padStart(8, '0') + ' ' + body + rest + '\n';
    }).join('');
  };
  const rows = honest.trim().split('\n');
  assert.equal(rebuild(rows), honest);
  const forged = {
    'hidden refusal': rebuild(rows.map(row => row.replace('"status":403', '"status":200'))),
    'other caller': rebuild(rows.map(row => row.replace('"caller":"loader"', '"caller":"ops"'))),
    'stripped signatures': rebuild(rows.map(row => row.replace(/ [0-9a-f]{128}$/, ''))),
    'first run only': rows.slice(0, 5).join('\n') + '\n'
  };
  for (const [name, text] of Object.entries(forged)) {
    writeFileSync(signed, text);
    assert.equal(check().status, 0, `${name} should pass the checksum`);
    const cut = name === 'first run only';
    assert.equal(check('--audit-public-key', publicKey).status === 0, cut, name);
    assert.notEqual(check('--audit-public-key', publicKey, '--audit-checkpoint', checkpoint).status, 0, name);
    if (!cut) assert.equal((await start(signed, grants, signing)).port, undefined, `started on a trail with ${name}`);
  }
  // A trail is continued only the way it began.
  writeFileSync(signed, honest);
  assert.equal((await start(signed)).port, undefined, 'continued a signed trail without the key');
  assert.equal((await start(trail, grants, signing)).port, undefined, 'signed an unsigned trail halfway');
  chmodSync(key, 0o644);
  assert.equal((await start(signed, grants, signing)).port, undefined, 'accepted a readable key');
  assert.equal(readFileSync(signed, 'utf8'), honest);
  console.log(`Audit trail passed: ${all.length} chained records, ${answered} writes answered before SIGKILL all recorded, ` +
    `${opened.size} interrupted requests without a response record, ${Object.keys(damages).length} kinds of damage refused, ${Object.keys(forged).length} forgeries of a signed trail detected, 3 rotations with ${sent} requests`);
} finally {
  for (const child of children) child.kill('SIGKILL');
  rmSync(root, {recursive: true, force: true});
}
