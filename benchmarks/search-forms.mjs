// Start one disposable loopback server with fresh tokens and check request
// forms that clients send with a search: the exists query, total tracking,
// size and from in the URL and a sort given as a string.
// No existing server is accepted.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {chmodSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32',
  'Usage: node benchmarks/search-forms.mjs BINARY (Unix only)');
const root = mkdtempSync(join(tmpdir(), 'rustsearch-search-forms-'));
let child;
process.on('exit', () => {
  child?.kill('SIGKILL');
  rmSync(root, {recursive: true, force: true});
});
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.once(signal, () => process.exit(1));

const token = () => randomBytes(32).toString('hex');
const tokens = {admin: token(), reader: token(), confined: token()};
const grants = join(root, 'tokens');
writeFileSync(grants, `${tokens.admin} admin\n${tokens.reader} read:items\n${tokens.confined} filter:items:kind:even\n`, {mode: 0o600});
chmodSync(grants, 0o600);
child = spawn(resolve(binary), ['--data', join(root, 'data'), '--bind', '127.0.0.1:0', '--auth-file', grants], {stdio: ['ignore', 'pipe', 'ignore']});
const lines = createInterface({input: child.stdout});
const greeting = (await lines[Symbol.asyncIterator]().next()).value;
lines.close();
const port = /^RustSearch listening on http:\/\/127\.0\.0\.1:(\d+)$/.exec(greeting ?? '')?.[1];
assert.ok(port, 'server did not start');

let requests = 0;
async function send(bearer, method, path, body, ndjson = false) {
  requests++;
  const response = await fetch(`http://127.0.0.1:${port}${path}`, {
    method, redirect: 'error', signal: AbortSignal.timeout(20000),
    body: body === undefined ? undefined : ndjson ? body : JSON.stringify(body),
    headers: {authorization: `Bearer ${bearer}`, ...(body === undefined ? {} : {'content-type': ndjson ? 'application/x-ndjson' : 'application/json'})}
  });
  const text = await response.text();
  let json = null;
  try { json = JSON.parse(text); } catch { /* refusals have no body */ }
  return {status: response.status, body: json, text};
}
const {admin, reader, confined} = tokens;

// Every optional field is absent, null or empty on a different cycle.
const rows = [];
for (let n = 0; n < 240; n++) {
  const row = {id: `d${String(n).padStart(3, '0')}`, n, kind: n % 2 === 0 ? 'even' : 'odd', title: `row ${n}`};
  if (n % 3 !== 0) row.color = ['red', 'blue', ''][n % 3 === 1 ? n % 2 : 2];
  if (n % 4 === 1) row.rank = n;
  if (n % 4 === 2) row.rank = null;
  if (n % 5 !== 0) row.price = n / 4;
  if (n % 6 !== 0) row.open = n % 2 === 0;
  if (n % 7 !== 0) row.seen = new Date(Date.UTC(2026, 0, 1 + n)).toISOString();
  if (n % 8 === 0) row.tags = [];
  if (n % 8 === 1) row.tags = ['a', 'b'];
  if (n % 9 !== 0) row.owner = {team: n % 2 === 0 ? 'west' : 'east'};
  rows.push(row);
}
const mapping = {mappings: {properties: {
  n: {type: 'long'}, kind: {type: 'keyword'}, title: {type: 'text'}, color: {type: 'keyword'}, rank: {type: 'long'}, price: {type: 'double'},
  open: {type: 'boolean'}, seen: {type: 'date'}, tags: {type: 'keyword'}, owner: {properties: {team: {type: 'keyword'}}}
}}};
assert.equal((await send(admin, 'PUT', '/items', mapping)).status, 200);
const load = rows.map(({id, ...source}) => JSON.stringify({index: {_id: id}}) + '\n' + JSON.stringify(source) + '\n').join('');
const loaded = await send(admin, 'POST', '/items/_bulk', load, true);
assert.deepEqual([loaded.status, loaded.body.errors], [200, false], loaded.text);
const search = (body, query = '', bearer = reader) => send(bearer, 'POST', '/items/_search' + query, body);

// 1. exists: a document has the field when it holds a value that is not
// null. An empty string is a value. An empty list is not.
const present = {
  color: r => r.color !== undefined, rank: r => r.rank !== undefined && r.rank !== null, price: r => r.price !== undefined,
  open: r => r.open !== undefined, seen: r => r.seen !== undefined, tags: r => (r.tags ?? []).length > 0, 'owner.team': r => r.owner !== undefined,
  n: () => true
};
let sets = 0;
async function expect(query, predicate, label) {
  const wanted = rows.filter(predicate).map(row => row.id).sort();
  const found = await search({query, size: 1000, _source: false});
  assert.equal(found.status, 200, `${label} ${found.text}`);
  assert.deepEqual(found.body.hits.hits.map(hit => hit._id).sort(), wanted, label);
  const counted = await send(reader, 'POST', '/items/_count', {query});
  assert.equal(counted.body.count, wanted.length, label);
  sets++;
  return found.body.hits.hits;
}
for (const [field, has] of Object.entries(present)) {
  const hits = await expect({exists: {field}}, has, `exists ${field}`);
  assert.ok(hits.every(hit => hit._score === 1), `exists ${field} scores 1`);
  await expect({bool: {must_not: [{exists: {field}}]}}, r => !has(r), `missing ${field}`);
}
await expect({bool: {filter: [{exists: {field: 'color'}}, {bool: {should: [{exists: {field: 'rank'}}, {bool: {must_not: [{exists: {field: 'seen'}}]}}]}}]}},
  r => present.color(r) && (present.rank(r) || !present.seen(r)), 'exists inside bool inside bool');
for (const body of [{field: 'title'}, {field: 'absent'}, {field: 'owner'}, {field: ''}, {field: ['color']}, {field: 'color', boost: 101}, {}, {name: 'color'}, 'color']) {
  const reply = await search({query: {exists: body}});
  assert.equal(reply.status, 400, `${JSON.stringify(body)} ${reply.text}`);
}

// 2. track_total_hits changes how the total is reported, never the hits.
const even = {term: {kind: 'even'}};
const base = await search({query: even, size: 3, sort: [{n: 'asc'}]});
assert.deepEqual(base.body.hits.total, {value: 120, relation: 'eq'});
const hits = base.body.hits.hits;
for (const [track, total] of [[true, {value: 120, relation: 'eq'}], [1000, {value: 120, relation: 'eq'}], [120, {value: 120, relation: 'eq'}],
  [119, {value: 119, relation: 'gte'}], [1, {value: 1, relation: 'gte'}], [false, undefined]]) {
  for (const reply of [await search({query: even, size: 3, sort: [{n: 'asc'}], track_total_hits: track}),
    await search({query: even, size: 3, sort: [{n: 'asc'}]}, `?track_total_hits=${track}`)]) {
    assert.equal(reply.status, 200, reply.text);
    assert.deepEqual(reply.body.hits.total, total, `track_total_hits ${track}`);
    assert.equal('total' in reply.body.hits, total !== undefined);
    assert.deepEqual(reply.body.hits.hits, hits);
  }
}
// The older integer form of the total needs an exact count.
const plain = await search({query: even, size: 3, sort: [{n: 'asc'}]}, '?rest_total_hits_as_int=true');
assert.equal(plain.body.hits.total, 120);
assert.deepEqual(plain.body.hits.hits, hits);
assert.equal((await search({query: even, track_total_hits: true}, '?rest_total_hits_as_int=true')).body.hits.total, 120);
assert.deepEqual((await search({query: even}, '?rest_total_hits_as_int=false')).body.hits.total, {value: 120, relation: 'eq'});

// 3. size and from in the URL page like the body does.
const ordered = rows.filter(r => r.kind === 'even').map(r => r.id);
for (const [size, from] of [[5, 0], [5, 5], [1, 119], [0, 0], [7, 118], [10, 120]]) {
  const inBody = await search({query: even, sort: [{n: 'asc'}], size, from, _source: false});
  const inUrl = await search({query: even, sort: [{n: 'asc'}], _source: false}, `?size=${size}&from=${from}`);
  const mixed = await search({query: even, sort: [{n: 'asc'}], _source: false, from}, `?size=${size}`);
  for (const reply of [inBody, inUrl, mixed]) {
    assert.equal(reply.status, 200, reply.text);
    assert.deepEqual(reply.body.hits.hits.map(hit => hit._id), ordered.slice(from, from + size), `size ${size} from ${from}`);
    assert.equal(reply.body.hits.total.value, 120);
  }
}
const get = await send(reader, 'GET', '/items/_search?size=2&from=1');
assert.deepEqual([get.status, get.body.hits.hits.length, get.body.hits.total.value], [200, 2, 240], get.text);

// 4. A sort given as a string is ascending.
for (const [asString, asObject] of [['n', [{n: 'asc'}]], [['n'], [{n: 'asc'}]], [['n', '_id'], [{n: 'asc'}, {_id: 'asc'}]], [['kind'], [{kind: 'asc'}]]]) {
  const left = await search({query: even, size: 20, sort: asString, _source: false});
  const right = await search({query: even, size: 20, sort: asObject, _source: false});
  assert.equal(left.status, 200, left.text);
  assert.deepEqual(left.body.hits.hits, right.body.hits.hits, JSON.stringify(asString));
}

// 5. The version and revision of a hit are those of a read by ID.
for (const [flags, fields] of [[{version: true}, ['_version']], [{seq_no_primary_term: true}, ['_seq_no', '_primary_term']],
  [{version: true, seq_no_primary_term: true}, ['_version', '_seq_no', '_primary_term']], [{version: false, seq_no_primary_term: false}, []]]) {
  for (const more of [{}, {_source: false}, {highlight: {fields: {title: {}}, encoder: 'html', number_of_fragments: 0}}]) {
    const body = {query: {match: {title: 'row'}}, size: 30, from: 5, ...more, ...flags};
    const batch = await send(reader, 'POST', '/items/_msearch', `{}\n${JSON.stringify({...body, highlight: undefined})}\n`, true);
    const single = await search(body);
    assert.equal(single.status, 200, single.text);
    for (const {hits: {hits}} of [single.body, batch.body.responses[0]]) {
      assert.equal(hits.length, 30);
      for (const hit of hits) {
        const row = (await send(reader, 'GET', `/items/_doc/${hit._id}`)).body;
        for (const name of ['_version', '_seq_no', '_primary_term']) assert.equal(hit[name], fields.includes(name) ? row[name] : undefined, name);
      }
    }
  }
}

// 6. Refused whole.
const refusedUrls = ['?size=-1', '?size=x', '?size=', '?from=-1', '?size=1&size=2', '?from=0&from=0', '?size=10001', '?from=10000&size=1', '?track_total_hits=0',
  '?track_total_hits=-1', '?track_total_hits=maybe', '?track_total_hits=true&track_total_hits=true', '?rest_total_hits_as_int=1',
  '?rest_total_hits_as_int=true&track_total_hits=false', '?rest_total_hits_as_int=true&track_total_hits=5', '?terminate_after=1', '?q=row'];
for (const query of refusedUrls) {
  const reply = await search({query: even}, query);
  assert.equal(reply.status, 400, `${query} ${reply.text}`);
}
const refusedBodies = [
  [{query: even, size: 1}, '?size=1'], [{query: even, from: 0}, '?from=0'], [{query: even, track_total_hits: true}, '?track_total_hits=true'],
  [{query: even, track_total_hits: false}, '?rest_total_hits_as_int=true'], [{query: even, track_total_hits: 3}, '?rest_total_hits_as_int=true'],
  [{query: even, track_total_hits: 0}, ''], [{query: even, track_total_hits: -1}, ''], [{query: even, track_total_hits: 'true'}, ''],
  [{query: even, track_total_hits: 1.5}, ''], [{query: even, track_total_hits: null}, ''], [{query: even, sort: ['absent']}, ''], [{query: even, sort: [7]}, ''],
  [{query: even, sort: ['n', 'kind']}, ''], [{query: even, version: 1}, ''], [{query: even, seq_no_primary_term: 'true'}, ''], [{query: even, version: true}, '?version=true']
];
for (const [body, query] of refusedBodies) {
  const reply = await search(body, query);
  assert.equal(reply.status, 400, `${JSON.stringify(body)} ${query} ${reply.text}`);
}
// Count and other routes do not take the paging options.
for (const path of ['/items/_count?size=1', '/items/_count?track_total_hits=true', '/items/_doc/d000?size=1', '/items/_mapping?from=0']) {
  assert.equal((await send(reader, 'GET', path)).status, 400, path);
}

// 7. A filter grant keeps its limits: total tracking works, exists is refused.
const own = await search({query: {match_all: {}}, size: 2, sort: [{n: 'asc'}], track_total_hits: 50}, '', confined);
assert.deepEqual([own.status, own.body.hits.total], [200, {value: 50, relation: 'gte'}], own.text);
assert.ok(own.body.hits.hits.every(hit => hit._source.kind === 'even'));
// Such a token sends no URL options at all, so it pages in the body.
const paged = await search({query: {match_all: {}}, sort: ['n'], size: 3, from: 1}, '', confined);
assert.deepEqual([paged.status, paged.body.hits.hits.map(hit => hit._id)], [200, ordered.slice(1, 4)], paged.text);
for (const query of ['?size=3', '?track_total_hits=true', '?rest_total_hits_as_int=true']) {
  assert.equal((await search({query: {match_all: {}}}, query, confined)).status, 403, query);
}
assert.equal((await search({query: {exists: {field: 'color'}}}, '', confined)).status, 403);
// A revision tells how often others write.
for (const name of ['version', 'seq_no_primary_term']) assert.equal((await search({query: even, [name]: true}, '', confined)).status, 403, name);
console.log(`Search forms passed: ${sets} exists result sets equal to the generated rows, total tracking, URL paging, string sorts and ${refusedUrls.length + refusedBodies.length + 19} refusals over ${requests} requests`);
child.kill('SIGKILL');
