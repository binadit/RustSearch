// Disposable loopback targets only. Every global search names an exact test
// index. Invalid or ambiguous headers are tested on our private CLI exclusively.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes, randomUUID} from 'node:crypto';
import {once} from 'node:events';
import {mkdtemp, rm, writeFile} from 'node:fs/promises';
import {request} from 'node:http';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';

const ndjson = (...lines) => lines.map(value => JSON.stringify(value) + '\n').join('');
const names = () => ['east', 'west', 'missing'].map(label => label + '-' + randomUUID());

// GET with a body requires node:http. Never follow redirects or print responses.
function send(port, method, path, status, data, token) {
  const body = typeof data === 'string' ? data : JSON.stringify(data ?? {});
  const headers = {
    'content-length': Buffer.byteLength(body),
    'content-type': path.endsWith('/_msearch') ? 'application/x-ndjson' : 'application/json'
  };
  if (token) headers.authorization = 'Bearer ' + token;
  return new Promise((accept, reject) => {
    const req = request({
      host: '127.0.0.1', port, path, method, headers, agent: false, signal: AbortSignal.timeout(15000)
    }, async response => {
      try {
        let text = '';
        response.setEncoding('utf8');
        for await (const chunk of response) {
          text += chunk;
          assert.ok(text.length <= 1_048_576, 'Unexpectedly large test response');
        }
        assert.equal(response.statusCode, status, method + ' ' + path + ' returned ' + response.statusCode);
        accept(status === 200 && text ? JSON.parse(text) : null);
      } catch (error) {
        reject(error);
      }
    });
    req.on('error', reject);
    req.end(body);
  });
}

async function probe(port, [east, west, missing], admin, reader) {
  const own = [];
  const all = {query: {match_all: {}}};
  const source = [{region: 'east', open: true}, {region: 'west', open: false}];
  try {
    for (const [i, index] of [east, west].entries()) {
      const mappings = {properties: {region: {type: 'keyword'}, open: {type: 'boolean'}}};
      await send(port, 'PUT', '/' + index, 200, {mappings}, admin);
      own.push(index);
      await send(port, 'PUT', '/' + index + '/_doc/shared?refresh=true', 201, source[i], admin);
    }
    const batch = ndjson(
      {index: east}, all,
      {index: missing}, all,
      {index: west}, {query: {term: {open: false}}},
      {index: west}, {sort: [{unknown: 'asc'}]},
      {index: east}, {query: {term: {open: false}}}
    );
    for (const method of ['GET', 'POST']) {
      const result = await send(port, method, '/_msearch', 200, batch, admin);
      assert.ok(Number.isFinite(result.took) && result.took >= 0);
      const rows = result.responses;
      assert.deepEqual(rows.map(row => row.status), [200, 404, 200, 400, 200]);
      assert.equal(rows[1].error.type, 'index_not_found_exception');
      assert.ok(rows[3].error.type && rows[3].error.reason);
      for (const [row, index, expected] of [[rows[0], east, source[0]], [rows[2], west, source[1]]]) {
        assert.equal(row.hits.total.value, 1);
        assert.equal(row.hits.hits.length, 1);
        const [hit] = row.hits.hits;
        assert.equal(hit._index, index);
        assert.equal(hit._id, 'shared');
        assert.deepEqual(hit._source, expected);
      }
      assert.equal(rows[4].hits.total.value, 0);
      assert.deepEqual(rows[4].hits.hits, []);
      if (reader) {
        // Even a reader allowed both physical indexes cannot use the global route
        // or switch targets using a header on a scoped request.
        const pair = ndjson({index: east}, all, {index: west}, all);
        await send(port, method, '/_msearch', 401, pair);
        await send(port, method, '/_msearch', 403, pair, reader);
        const scoped = '/' + east + '/_msearch';
        await send(port, method, scoped, 403, pair, reader);
        const permitted = await send(port, method, scoped, 200, ndjson({}, all), reader);
        assert.deepEqual(permitted.responses[0].hits.hits[0]._source, source[0]);
      }
    }
    if (admin) {
      for (const header of [{}, {index: [east]}, {index: east + '*'}, {index: east + ',' + west}]) {
        await send(port, 'POST', '/_msearch', 400, ndjson(header, all), admin);
      }
      console.log(port, 'Private CLI authorization, scoped isolation and invalid headers passed');
    }
    console.log(port, 'Global multi-search passed: 5 ordered responses each for GET and POST');
  } finally {
    const results = await Promise.allSettled(own.map(index => send(port, 'DELETE', '/' + index, 200, '', admin)));
    assert.ok(results.every(item => item.status === 'fulfilled'), 'Test index cleanup failed');
  }
}

async function privateProbe(binary) {
  const root = await mkdtemp(join(tmpdir(), 'rustsearch-global-'));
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
assert.ok(binary || args.length, 'Usage: node benchmarks/global-msearch.mjs [--private BINARY] [PORT ...]');
for (const port of args) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port) <= 65535);
}
if (binary) await privateProbe(binary);
for (const port of args) await probe(Number(port), names());
