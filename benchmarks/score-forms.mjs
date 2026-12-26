// Compare constant_score and dis_max with sets and scores that follow from
// the parts. With a second port the same checks run against a disposable
// OpenSearch. Creates and removes one uniquely named index per server.
import assert from 'node:assert/strict';
import {randomBytes} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok((ports.length === 1 || ports.length === 2) && ports.every(port => /^[1-9]\d{0,4}$/.test(port)),
  'Usage: node benchmarks/score-forms.mjs PORT [OPENSEARCH_PORT]');
const index = `score-forms-${randomBytes(6).toString('hex')}`;
const colors = ['red', 'green', 'blue'];
const words = ['alpha', 'beta', 'gamma', 'delta', 'omega'];
const rows = Array.from({length: 240}, (_, n) => ({
  id: `d${n}`, n, color: colors[n % 3], open: n % 2 === 0,
  title: words.filter((_, k) => (n >> k) % 2 === 1).join(' ') || 'none',
  body: words.filter((_, k) => (n * 7 + k) % 4 === 0).join(' ') || 'none'
}));
const has = (row, field, word) => row[field].split(' ').includes(word);
const term = (field, value) => ({term: {[field]: value}});
const match = (field, word) => ({match: {[field]: word}});
const fixed = (filter, boost) => ({constant_score: {filter, ...(boost === undefined ? {} : {boost})}});
const best = (queries, tie) => ({dis_max: {queries, ...(tie === undefined ? {} : {tie_breaker: tie})}});
const near = (a, b, label) => assert.ok(Math.abs(a - b) <= 1e-4 * Math.max(1, Math.abs(b)), `${label}: ${a} is not ${b}`);
let queries = 0, scores = 0, refusals = 0;

async function check(port, own) {
  const send = async (method, path, body, type = 'application/json') => {
    const response = await fetch(`http://127.0.0.1:${port}${path}`, {
      method, redirect: 'error', signal: AbortSignal.timeout(30000),
      ...(body === undefined ? {} : {body: typeof body === 'string' ? body : JSON.stringify(body), headers: {'content-type': type}})
    });
    return {status: response.status, body: await response.json().catch(() => null)};
  };
  const text = {type: 'text'}, long = {type: 'long'}, keyword = {type: 'keyword'};
  const made = await send('PUT', `/${index}`, {mappings: {properties: {n: long, color: keyword, open: {type: 'boolean'}, title: text, body: text}}});
  assert.equal(made.status, 200, JSON.stringify(made.body));
  try {
    const load = rows.map(({id, ...row}) => `${JSON.stringify({index: {_id: id}})}\n${JSON.stringify(row)}\n`).join('');
    const loaded = await send('POST', `/${index}/_bulk?refresh=true`, load, 'application/x-ndjson');
    assert.deepEqual([loaded.status, loaded.body.errors], [200, false]);
    const run = async query => {
      const found = await send('POST', `/${index}/_search`, {query, size: 500});
      assert.equal(found.status, 200, `${JSON.stringify(query)} ${JSON.stringify(found.body)}`);
      queries++;
      return new Map(found.body.hits.hits.map(hit => [hit._id, hit._score]));
    };
    // The score of a document that must match, or undefined for the others.
    const expect = async (query, score) => {
      const found = await run(query), label = JSON.stringify(query);
      const wanted = new Map(rows.map(row => [row.id, score(row)]).filter(([, value]) => value !== undefined));
      assert.deepEqual([...found.keys()].sort(), [...wanted.keys()].sort(), label);
      for (const [id, value] of wanted) { near(found.get(id), value, `${label} ${id}`); scores++; }
      const counted = await send('POST', `/${index}/_count`, {query});
      assert.equal(counted.body.count, wanted.size, label);
    };
    const red = row => row.color === 'red';
    await expect(fixed(term('color', 'red')), row => red(row) ? 1 : undefined);
    await expect(fixed(term('color', 'red'), 2.5), row => red(row) ? 2.5 : undefined);
    await expect(fixed(term('color', 'red'), 0), row => red(row) ? 0 : undefined);
    await expect(fixed(match('title', 'beta'), 3), row => has(row, 'title', 'beta') ? 3 : undefined);
    await expect(fixed({bool: {must: [match('title', 'beta')], must_not: [term('open', true)]}}, 4),
      row => has(row, 'title', 'beta') && !row.open ? 4 : undefined);
    await expect({bool: {should: [fixed(term('color', 'red'), 2), fixed(term('open', true), 3), fixed({range: {n: {lt: 20}}}, 10)]}},
      row => (red(row) ? 2 : 0) + (row.open ? 3 : 0) + (row.n < 20 ? 10 : 0) || undefined);
    await expect({bool: {must: [fixed({match_all: {}}, 7)], filter: [fixed(term('color', 'red'), 9)], must_not: [fixed(term('open', true))]}},
      row => red(row) && !row.open ? 7 : undefined);
    await expect(fixed(fixed(term('color', 'red'), 5), 6), row => red(row) ? 6 : undefined);

    // Scores of single words come from the server itself. The combination
    // must be the best of them plus the given part of the rest.
    const parts = [await run(match('title', 'alpha')), await run(match('body', 'alpha')), await run(match('title', 'gamma'))];
    const clauses = [match('title', 'alpha'), match('body', 'alpha'), match('title', 'gamma')];
    for (const tie of [undefined, 0, 0.3, 1]) {
      const score = row => {
        const own = parts.map(part => part.get(row.id)).filter(value => value !== undefined);
        if (own.length === 0) return undefined;
        const most = Math.max(...own);
        return most + (tie ?? 0) * (own.reduce((sum, value) => sum + value, 0) - most);
      };
      await expect(best(clauses, tie), score);
      await expect({bool: {must: [best(clauses, tie)], filter: [term('color', 'red')]}}, row => red(row) ? score(row) : undefined);
      await expect({bool: {should: [best(clauses, tie), fixed(term('color', 'red'), 2)]}},
        row => score(row) === undefined && !red(row) ? undefined : (score(row) ?? 0) + (red(row) ? 2 : 0));
    }
    await expect(best([fixed(term('color', 'red'), 2), fixed(term('open', true), 3)], 0.5),
      row => ({'true,true': 4, 'true,false': 2, 'false,true': 3})[`${red(row)},${row.open}`]);
    await expect(best([term('color', 'none'), {bool: {must_not: [{match_all: {}}]}}]), () => undefined);
    await expect(best([best([fixed(term('color', 'red'), 2)]), fixed(term('color', 'blue'), 1)]),
      row => ({red: 2, blue: 1})[row.color]);

    // A boost multiplies the score that the clause has without it.
    for (const [clause, raised] of [
      [match('title', 'beta'), {match: {title: {query: 'beta', boost: 2.5}}}],
      [{match: {title: {query: 'beta gamma', operator: 'and'}}}, {match: {title: {query: 'beta gamma', operator: 'and', boost: 2.5}}}],
      [{match_phrase: {title: 'beta gamma'}}, {match_phrase: {title: {query: 'beta gamma', boost: 2.5}}}],
      [{range: {n: {lt: 20}}}, {range: {n: {lt: 20, boost: 2.5}}}],
      [{terms: {color: ['red', 'blue']}}, {terms: {color: ['red', 'blue'], boost: 2.5}}],
      [{ids: {values: ['d1', 'd2']}}, {ids: {values: ['d1', 'd2'], boost: 2.5}}],
      [{exists: {field: 'color'}}, {exists: {field: 'color', boost: 2.5}}],
      [{match_all: {}}, {match_all: {boost: 2.5}}],
      [term('color', 'red'), {term: {color: {value: 'red', boost: 2.5}}}]
    ]) {
      const base = await run(clause);
      const [first] = base.keys(), why = await send('POST', `/${index}/_explain/${first}`, {query: raised});
      assert.equal(why.body.matched, true);
      near(why.body.explanation.value, base.get(first) * 2.5, `explanation of ${JSON.stringify(raised)}`);
      assert.ok(base.size > 0 && base.size <= rows.length);
      const times = factor => row => base.has(row.id) ? base.get(row.id) * factor : undefined;
      await expect(raised, times(2.5));
      await expect({bool: {should: [raised, fixed(term('open', true), 1)]}},
        row => base.has(row.id) || row.open ? (times(2.5)(row) ?? 0) + (row.open ? 1 : 0) : undefined);
      await expect({bool: {filter: [raised], must: [fixed(term('open', true), 3)]}}, row => base.has(row.id) && row.open ? 3 : undefined);
    }

    // A later filter changes the hits and their total, not the counts.
    const page = await send('POST', `/${index}/_search`, {query: match('title', 'beta'), post_filter: term('color', 'red'), size: 500,
      aggs: {colors: {terms: {field: 'color'}}, sum: {sum: {field: 'n'}}}});
    const base = await run(match('title', 'beta')), beta = rows.filter(row => has(row, 'title', 'beta'));
    assert.equal(page.body.hits.total.value, beta.filter(red).length);
    assert.deepEqual(page.body.hits.hits.map(hit => hit._id).sort(), beta.filter(red).map(row => row.id).sort());
    for (const hit of page.body.hits.hits) near(hit._score, base.get(hit._id), 'score behind a later filter');
    assert.deepEqual(Object.fromEntries(page.body.aggregations.colors.buckets.map(row => [row.key, row.doc_count])),
      Object.fromEntries(colors.map(color => [color, beta.filter(row => row.color === color).length])));
    assert.equal(page.body.aggregations.sum.value, beta.reduce((sum, row) => sum + row.n, 0));
    const sorted = await send('POST', `/${index}/_search`, {post_filter: {bool: {must_not: [term('color', 'red')]}}, sort: [{n: 'desc'}], size: 3, from: 2});
    assert.deepEqual([sorted.body.hits.total.value, ...sorted.body.hits.hits.map(hit => hit._id)],
      [160, ...rows.filter(row => !red(row)).reverse().slice(2, 5).map(row => row.id)]);

    const explained = await send('POST', `/${index}/_explain/d6`, {query: best([fixed(term('color', 'red'), 2), fixed(term('open', true), 3)], 0.5)});
    assert.equal(explained.body.matched, true);
    near(explained.body.explanation.value, 4, 'explanation');

    const refused = [
      {constant_score: {}},
      {constant_score: {boost: 2}},
      {constant_score: {query: term('color', 'red')}},
      {constant_score: {filter: term('color', 'red'), boost: -1}},
      {constant_score: {filter: term('color', 'red'), other: 1}},
      {dis_max: {}},
      {dis_max: {queries: [term('color', 'red')], other: 1}},
      {dis_max: {queries: [{unknown: {}}]}}
    ];
    // Limits and forms that OpenSearch accepts.
    if (own) refused.push(
      {match: {title: {query: 'beta', boost: 101}}},
      {match: {title: {query: 'beta', boost: '2'}}},
      {match: {title: {query: 'beta', boost: 2, rustsearch_bm25: {k1: 1.2, b: 0.5}}}},
      {match_phrase: {title: {query: 'beta gamma', boost: 2, slop: 1}}},
      {prefix: {color: {value: 're', boost: 2}}},
      {range: {n: {boost: 2}}},
      {bool: {must: [term('color', 'red')], boost: 2}},
      {constant_score: {filter: [term('color', 'red')]}},
      {constant_score: {filter: term('color', 'red'), boost: 101}},
      {constant_score: {filter: term('color', 'red'), boost: '2'}},
      {constant_score: {filter: term('color', 'red')}, term: {color: 'red'}},
      {dis_max: {queries: []}},
      {dis_max: {queries: term('color', 'red')}},
      {dis_max: {queries: [term('color', 'red')], tie_breaker: 1.1}},
      {dis_max: {queries: [term('color', 'red')], tie_breaker: -0.1}},
      {dis_max: {queries: [term('color', 'red')], boost: 2}},
      {dis_max: {queries: Array.from({length: 32}, (_, n) => term('n', n))}},
      fixed({prefix: {color: 're'}}),
      best([{wildcard: {color: 're*'}}]),
      best([{match: {title: {query: 'alpah', fuzziness: 1}}}]),
      Array.from({length: 5}).reduce(query => fixed(query), term('color', 'red')),
      Array.from({length: 5}).reduce(query => best([query]), term('color', 'red'))
    );
    for (const query of refused) {
      const reply = await send('POST', `/${index}/_search`, {query});
      assert.equal(reply.status, 400, `${JSON.stringify(query)} ${reply.status}`);
      refusals++;
    }
    for (const post_filter of [{}, {unknown: {}}, [], ...(own ? [{match: {title: {query: 'alpah', fuzziness: 1}}}, {match_bool_prefix: {title: 'alp'}}] : [])]) {
      const reply = await send('POST', `/${index}/_search`, {post_filter});
      assert.equal(reply.status, 400, JSON.stringify(post_filter));
      refusals++;
    }
    if (own) assert.equal((await send('POST', `/${index}/_count`, {post_filter: term('color', 'red')})).status, 400);
    await expect(Array.from({length: 4}).reduce(query => fixed(query, 3), term('color', 'red')), row => red(row) ? 3 : undefined);
  } finally {
    await send('DELETE', `/${index}`);
  }
}
for (const [at, port] of ports.entries()) await check(port, at === 0);
console.log(`Score forms passed on ${ports.length} server(s): ${queries} queries, ${scores} scores, ${refusals} refusals`);
