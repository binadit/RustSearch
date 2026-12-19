// Start one disposable loopback server with fresh tokens and check bool
// queries inside bool queries against sets computed from generated rows.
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
  'Usage: node benchmarks/nested-bool.mjs BINARY (Unix only)');
const root = mkdtempSync(join(tmpdir(), 'rustsearch-nested-bool-'));
let child;
process.on('exit', () => {
  child?.kill('SIGKILL');
  rmSync(root, {recursive: true, force: true});
});
for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) process.once(signal, () => process.exit(1));

const token = () => randomBytes(32).toString('hex');
const tokens = {admin: token(), reader: token(), confined: token()};
const grants = join(root, 'tokens');
writeFileSync(grants, `${tokens.admin} admin\n${tokens.reader} read:items\n${tokens.confined} filter:items:color:red\n`, {mode: 0o600});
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

// Rows whose fields cycle with different periods, so every combination occurs.
const colors = ['red', 'green', 'blue', 'black', 'white'];
const sizes = ['s', 'm', 'l'];
const words = ['alpha', 'beta', 'gamma', 'delta', 'omega', 'sigma', 'kappa'];
const rows = [];
for (let n = 0; n < 630; n++) {
  rows.push({id: `d${n}`, n, color: colors[n % 5], size: sizes[n % 3], open: n % 2 === 0, title: `${words[n % 7]} ${words[(n * 3 + 1) % 7]}`});
}
const mapping = {mappings: {properties: {n: {type: 'long'}, color: {type: 'keyword'}, size: {type: 'keyword'}, open: {type: 'boolean'}, title: {type: 'text'}}}};
assert.equal((await send(admin, 'PUT', '/items', mapping)).status, 200);
const load = rows.map(({id, ...source}) => JSON.stringify({index: {_id: id}}) + '\n' + JSON.stringify(source) + '\n').join('');
const loaded = await send(admin, 'POST', '/items/_bulk', load, true);
assert.deepEqual([loaded.status, loaded.body.errors], [200, false], loaded.text);

const has = word => row => row.title.split(' ').includes(word);
const term = (field, value) => ({term: {[field]: value}});
const bool = groups => ({bool: groups});
let compared = 0;
// The IDs a query returns, from search and from count, against a predicate.
async function expect(query, predicate, label) {
  const wanted = rows.filter(predicate).map(row => row.id).sort();
  const found = await send(reader, 'POST', '/items/_search', {query, size: 1000, _source: false});
  assert.equal(found.status, 200, `${label} ${found.text}`);
  assert.deepEqual(found.body.hits.hits.map(hit => hit._id).sort(), wanted, label);
  assert.equal(found.body.hits.total.value, wanted.length, label);
  const counted = await send(reader, 'POST', '/items/_count', {query});
  assert.equal(counted.body.count, wanted.length, label);
  compared++;
  return found.body.hits.hits;
}

await expect(bool({filter: [bool({should: [term('color', 'red'), term('color', 'blue')]}), term('open', true)]}),
  r => (r.color === 'red' || r.color === 'blue') && r.open, 'either color and open');
await expect(bool({
  must: [bool({should: [term('color', 'red'), bool({must: [term('size', 'l'), {range: {n: {gte: 300}}}]})]})],
  must_not: [bool({filter: [term('open', false), {range: {n: {lt: 50}}}]})]
}), r => (r.color === 'red' || (r.size === 'l' && r.n >= 300)) && !(!r.open && r.n < 50), 'alternative with a conjunction, minus a conjunction');
await expect(bool({should: [
  bool({must: [term('color', 'green'), bool({should: [term('size', 's'), bool({must_not: [term('open', true)]})]})]}),
  bool({filter: [{range: {n: {gte: 600}}}]})
]}), r => (r.color === 'green' && (r.size === 's' || !r.open)) || r.n >= 600, 'three levels below the top');
await expect(bool({should: [
  bool({should: [term('color', 'red'), term('size', 'm'), term('open', true)], minimum_should_match: 2}),
  bool({must: [{match: {title: 'alpha'}}]}),
  {range: {n: {lt: 100}}}
], minimum_should_match: 2}), r => {
  const inner = [r.color === 'red', r.size === 'm', r.open].filter(Boolean).length >= 2;
  return [inner, has('alpha')(r), r.n < 100].filter(Boolean).length >= 2;
}, 'minimum_should_match at two levels');
await expect(bool({filter: [bool({must_not: [term('color', 'black'), term('size', 's')]})]}),
  r => r.color !== 'black' && r.size !== 's', 'a bool of exclusions only');
await expect(bool({must: [bool({})], filter: [term('color', 'white')]}), r => r.color === 'white', 'an empty bool matches everything');
await expect(bool({must: [bool({should: [{match: {title: 'alpha'}}, {match_phrase: {title: 'beta omega'}}]})], must_not: [bool({must: [term('color', 'green')]})]}),
  r => (has('alpha')(r) || r.title === 'beta omega') && r.color !== 'green', 'text clauses inside a bool');
await expect(bool({filter: [bool({should: [{terms: {color: ['red', 'white']}}, {ids: {values: ['d1', 'd2', 'd3']}}]}), bool({should: [term('size', 'l'), term('size', 'm')]})]}),
  r => (r.color === 'red' || r.color === 'white' || ['d1', 'd2', 'd3'].includes(r.id)) && r.size !== 's', 'terms and ids inside a bool');
await expect(bool({filter: [bool({should: [{multi_match: {query: 'sigma', fields: ['title', 'color']}}, {match: {title: {query: 'kappa omega', operator: 'and'}}}]})]}),
  r => has('sigma')(r) || (has('kappa')(r) && has('omega')(r)), 'multi_match and an operator inside a bool');
// A single clause may stand where a list is expected, at every level.
await expect(bool({filter: bool({should: bool({must: term('color', 'blue')})})}), r => r.color === 'blue', 'single clauses without lists');
// match_none matches nothing, alone and inside.
await expect({match_none: {}}, () => false, 'match_none');
await expect(bool({must: [{match_none: {}}]}), () => false, 'match_none as a requirement');
await expect(bool({should: [{match_none: {}}, term('color', 'red')]}), r => r.color === 'red', 'match_none as an alternative');
await expect(bool({must_not: [{match_none: {}}]}), () => true, 'match_none excluded');
await expect(bool({filter: [bool({should: [bool({must: [{match_none: {}}]}), term('size', 's')]})]}), r => r.size === 's', 'match_none below a bool');

// A bool in a filter adds no score. One in must passes its score on.
const plain = await expect({match: {title: 'gamma'}}, has('gamma'), 'plain match');
const scores = Object.fromEntries(plain.map(hit => [hit._id, hit._score]));
assert.ok(plain.every(hit => hit._score > 0));
const filtered = await expect(bool({must: [{match: {title: 'gamma'}}], filter: [bool({should: [term('open', true), term('color', 'red')]})]}),
  r => has('gamma')(r) && (r.open || r.color === 'red'), 'scored match with a bool filter');
for (const hit of filtered) assert.equal(hit._score, scores[hit._id], hit._id);
const passed = await expect(bool({must: [bool({must: [{match: {title: 'gamma'}}]})]}), has('gamma'), 'match inside a required bool');
for (const hit of passed) assert.ok(Math.abs(hit._score - scores[hit._id]) < 1e-5, hit._id);

// The same parser serves delete by query.
const sweep = bool({filter: [bool({should: [term('color', 'black'), bool({must: [term('size', 's'), {range: {n: {gte: 600}}}]})]})]});
const doomed = rows.filter(r => r.color === 'black' || (r.size === 's' && r.n >= 600)).length;
const swept = await send(admin, 'POST', '/items/_delete_by_query', {query: sweep});
assert.deepEqual([swept.status, swept.body.deleted], [200, doomed], swept.text);
for (let at = rows.length - 1; at >= 0; at--) if (rows[at].color === 'black' || (rows[at].size === 's' && rows[at].n >= 600)) rows.splice(at, 1);
await expect({match_all: {}}, () => true, 'after the deletion');

// Refused whole: too deep, too many clauses, and clauses that only the
// outermost bool accepts.
const deep = levels => { let query = term('color', 'red'); for (let i = 0; i < levels; i++) query = bool({must: [query]}); return query; };
assert.equal((await send(reader, 'POST', '/items/_count', {query: deep(5)})).body.count, rows.filter(r => r.color === 'red').length);
const many = count => bool({should: Array.from({length: count}, (_, n) => term('n', n))});
assert.equal((await send(reader, 'POST', '/items/_count', {query: bool({filter: [many(15), many(15)]})})).status, 200);
const refused = [
  deep(6),
  deep(40),
  bool({filter: [many(16), many(16)]}),
  bool({filter: [bool({should: Array.from({length: 33}, (_, n) => term('n', n))})]}),
  bool({filter: [bool({must: [{prefix: {color: 're'}}]})]}),
  bool({filter: [bool({must: [{wildcard: {color: 're*'}}]})]}),
  bool({filter: [bool({must: [{regexp: {color: 're.'}}]})]}),
  bool({must: [bool({must: [{match: {title: {query: 'alpah', fuzziness: 1}}}]})]}),
  bool({must: [bool({must: [{match_bool_prefix: {title: 'alp'}}]})]}),
  bool({must: [bool({must: [{match: {title: {query: 'alpha', rustsearch_bm25: {k1: 1.2, b: 0.5}}}}]})]}),
  bool({must: [bool({must: [{match_phrase: {title: {query: 'alpha beta', slop: 2}}}]})]}),
  bool({must: [bool({must: [{function_score: {query: term('color', 'red'), boost_mode: 'replace', weight: 2}}]})]}),
  bool({filter: [bool({filter: [{geo_distance: {distance: '1km', color: {lat: 1, lon: 1}}}]})]}),
  bool({filter: [bool({must: [term('color', 'red')], other: []})]}),
  bool({filter: [bool([])]}),
  bool({filter: [bool({should: []})]}),
  bool({filter: [{bool: {must: [term('color', 'red')]}, term: {size: 's'}}]}),
  bool({filter: [bool({should: [term('color', 'red')], minimum_should_match: 'x'})]}),
  {match_none: {boost: 1}},
  bool({filter: [bool({must: [term('absent', 'x')]})]})
];
for (const query of refused) {
  for (const path of ['/items/_search', '/items/_count']) {
    const reply = await send(reader, 'POST', path, {query});
    assert.equal(reply.status, 400, `${JSON.stringify(query)} ${reply.text}`);
  }
}
// A filter grant joins its condition to one flat bool and refuses more.
const flat = await send(confined, 'POST', '/items/_count', {query: bool({filter: [term('open', true)]})});
assert.deepEqual([flat.status, flat.body.count], [200, rows.filter(r => r.color === 'red' && r.open).length], flat.text);
for (const query of [bool({filter: [bool({should: [term('open', true)]})]}), bool({should: [bool({must_not: [term('color', 'red')]})]}), {match_none: {}}]) {
  assert.equal((await send(confined, 'POST', '/items/_count', {query})).status, 403, JSON.stringify(query));
}
console.log(`Nested bool passed: ${compared} result sets equal to the generated rows, ${refused.length} refused queries and a filter grant, over ${requests} requests`);
child.kill('SIGKILL');
