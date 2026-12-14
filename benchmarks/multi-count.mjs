// Disposable loopback targets only. Each run creates two uniquely named indexes.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes, randomUUID} from 'node:crypto';
import {once} from 'node:events';
import {mkdtemp, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';

const names = () => ['jan', 'feb', 'missing'].map(label => label + '-' + randomUUID());

async function probe(port, [jan, feb, missing], admin, scoped) {
  const owned = [];
  async function send(method, path, status, body, token = admin) {
    const headers = {'content-type': 'application/json'};
    if (token) headers.authorization = 'Bearer ' + token;
    const response = await fetch('http://127.0.0.1:' + port + path, {
      method, headers, body: JSON.stringify(body), redirect: 'error', signal: AbortSignal.timeout(30000)
    });
    const text = await response.text();
    assert.equal(response.status, status, method + ' ' + path + ' returned ' + response.status);
    return text ? JSON.parse(text) : {};
  }
  try {
    for (const index of [jan, feb]) {
      await send('PUT', '/' + index, 200, {mappings: {properties: {sku: {type: 'keyword'}}}});
      owned.push(index);
      for (const [id, sku] of [[1, 'blue'], [2, index]]) {
        await send('PUT', '/' + index + '/_doc/' + id, 201, {sku});
      }
      await send('POST', '/' + index + '/_refresh', 200);
    }
    const query = {query: {term: {sku: 'blue'}}};
    for (const separator of [',', '%2C']) {
      const path = '/' + jan + separator + feb + '/_count';
      for (const [method, body, expected] of [['GET', undefined, 4], ['POST', query, 2]]) {
        const result = await send(method, path, 200, body);
        assert.equal(result.count, expected);
        assert.equal(result._shards.total, 2);
        assert.equal(result._shards.successful, 2);
        assert.equal(result._shards.failed, 0);
        if (scoped) await send(method, path, 403, body, scoped);
      }
    }
    if (scoped) assert.equal((await send('GET', '/' + jan + '/_count', 200, undefined, scoped)).count, 2);
    const error = await send('POST', '/' + jan + ',' + missing + '/_count', 404, query);
    assert.equal(error.count, undefined);
    console.log(port, 'Combined counts, filtered totals and missing targets passed', scoped ? '(including CLI scope isolation)' : '');
  } finally {
    const cleanup = await Promise.allSettled(owned.map(index => send('DELETE', '/' + index, 200)));
    assert.ok(cleanup.every(item => item.status === 'fulfilled'), 'Test index cleanup failed');
  }
}

async function privateProbe(binary) {
  const root = await mkdtemp(join(tmpdir(), 'rustsearch-multi-count-'));
  const targets = names();
  const admin = randomBytes(32).toString('hex');
  const reader = randomBytes(32).toString('hex');
  const auth = join(root, 'auth');
  try {
    await writeFile(auth, admin + ' admin\n' + reader + ' read:' + targets[0] + ' read:' + targets[1] + '\n', {mode: 0o600});
    const child = spawn(resolve(binary), ['--data', join(root, 'data'), '--auth-file', auth, '--bind', '127.0.0.1:0'],
      {stdio: ['ignore', 'pipe', 'inherit']});
    const closed = new Promise(accept => child.once('close', accept));
    const lines = createInterface({input: child.stdout});
    try {
      const [line] = await Promise.race([
        once(lines, 'line', {signal: AbortSignal.timeout(10000)}),
        once(child, 'error').then(([error]) => { throw error; })
      ]);
      const address = /^RustSearch listening on http:\/\/127\.0\.0\.1:(\d+)$/.exec(line);
      assert.ok(address, 'Expected a local RustSearch listener');
      await probe(Number(address[1]), targets, admin, reader);
    } finally {
      lines.close();
      child.kill('SIGTERM');
      await closed;
    }
  } finally {
    await rm(root, {recursive: true, force: true});
  }
}

const args = process.argv.slice(2);
const binary = args[0] === '--private' ? args.splice(0, 2)[1] : undefined;
assert.ok(binary || args.length, 'Usage: node benchmarks/multi-count.mjs [--private BINARY] [PORT ...]');
for (const port of args) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port) <= 65535);
}
if (binary) await privateProbe(binary);
for (const port of args) await probe(Number(port), names());
