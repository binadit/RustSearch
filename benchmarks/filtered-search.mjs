// Start one disposable loopback server with fresh tokens and check that a
// filter grant sees only its own documents. No existing server is accepted.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {chmodSync, mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {gzipSync} from 'node:zlib';

const [binary, ...extra] = process.argv.slice(2);
assert.ok(binary && extra.length === 0 && process.platform !== 'win32',
  'Usage: node benchmarks/filtered-search.mjs BINARY (Unix only)');
const root = mkdtempSync(join(tmpdir(), 'rustsearch-filter-'));
const token = () => randomBytes(32).toString('hex');
const tokens = {admin: token(), west: token(), east: token(), unmapped: token(), reader: token(), masked: token(), view: token(), edit: token(), westEdit: token(), lost: token()};
const grants = join(root, 'tokens');
writeFileSync(grants, [
  `${tokens.admin} admin`, `${tokens.west} filter:tickets:team:west`, `${tokens.east} filter:tickets:team:east`,
  `${tokens.unmapped} filter:tickets:absent:west`, `${tokens.reader} read:tickets`,
  `${tokens.masked} filter:tickets:team:west fields:subject,n,owner.name name:west-masked`,
  `${tokens.view} view:tickets fields:subject,n,owner.name`, `${tokens.edit} edit:tickets fields:subject,n,owner.name name:editor`,
  `${tokens.westEdit} edit:tickets:team:west fields:subject,n,owner.name name:west-editor`, `${tokens.lost} edit:tickets:absent:west fields:subject`, ''
].join('\n'), {mode: 0o600});
chmodSync(grants, 0o600);

let child;
try {
  // A malformed grant must prevent startup instead of widening access.
  for (const bad of ['filter:tickets:team', 'filter:tickets:team:we*st', 'filter:tickets:_id:x', 'filter:tickets:team:west read:tickets',
    'filter:tickets:team:west fields:', 'filter:tickets:team:west fields:subject,subject', 'filter:tickets:team:west fields:_id',
    'filter:tickets:team:west fields:sub*', 'filter:tickets:team:west fields:subject fields:n', 'filter:tickets:team:west subject',
    'filter:tickets:team:${sub}', 'view:tickets', 'view:tickets fields:', 'view:Tickets fields:subject', 'view:tickets fields:_id',
    'view:tickets fields:subject read:tickets', 'edit:tickets', 'edit:tickets fields:', 'edit:tickets fields:subject write:tickets',
    'edit:tickets:team:west', 'edit:tickets:team:west fields:team', 'edit:tickets:team:west fields:subject,team.keyword', 'edit:tickets:owner.team:west fields:owner', 'edit:tickets:team fields:subject', 'read:tickets fields:subject']) {
    const file = join(root, 'bad');
    writeFileSync(file, `${token()} ${bad}\n`, {mode: 0o600});
    chmodSync(file, 0o600);
    const failed = spawn(resolve(binary), ['--data', join(root, 'never'), '--bind', '127.0.0.1:0', '--auth-file', file], {stdio: ['ignore', 'pipe', 'ignore']});
    // A server that starts anyway would never exit by itself.
    failed.stdout.once('data', () => failed.kill('SIGKILL'));
    const code = await new Promise(done => failed.once('close', done));
    assert.ok(code > 0, `started with ${bad}`);
  }
  child = spawn(resolve(binary), ['--data', join(root, 'data'), '--bind', '127.0.0.1:0', '--auth-file', grants],
    {stdio: ['ignore', 'pipe', 'ignore']});
  const lines = createInterface({input: child.stdout});
  const greeting = (await lines[Symbol.asyncIterator]().next()).value;
  lines.close();
  const port = /^RustSearch listening on http:\/\/127\.0\.0\.1:(\d+)$/.exec(greeting ?? '')?.[1];
  assert.ok(port, 'server did not start');

  const seen = [];
  // A reply that repeats the IDs of the request names foreign ones by itself.
  async function send(bearer, method, path, body, headers = {}, echoes = false) {
    const raw = body instanceof Uint8Array || typeof body === 'string';
    const response = await fetch(`http://127.0.0.1:${port}${path}`, {
      method, body: body === undefined ? undefined : raw ? body : JSON.stringify(body),
      redirect: 'error', signal: AbortSignal.timeout(20000),
      headers: {authorization: `Bearer ${bearer}`, ...(body === undefined ? {} : {'content-type': 'application/json'}), ...headers}
    });
    const text = await response.text();
    if (bearer !== tokens.admin) {
      assert.equal(response.headers.get('cache-control'), 'no-store', `${method} ${path}`);
      seen.push({bearer, text: echoes ? text.replaceAll(/"_id":"[a-z0-9]+"/g, '') : text});
    }
    let json = null;
    try { json = JSON.parse(text); } catch { /* refusals have no body */ }
    return {status: response.status, body: json, text};
  }

  const mapping = {mappings: {properties: {team: {type: 'keyword'}, subject: {type: 'text'}, code: {type: 'keyword'}, n: {type: 'long'},
    owner: {properties: {name: {type: 'keyword'}, phone: {type: 'keyword'}}}}}};
  assert.equal((await send(tokens.admin, 'PUT', '/tickets', mapping)).status, 200);
  assert.equal((await send(tokens.admin, 'PUT', '/other', mapping)).status, 200);
  const rows = [];
  for (let n = 0; n < 5; n++) rows.push([`w${n}`, {team: 'west', subject: `printer offline walrus ${n}`, code: `WEST-CODE-${n}`, n, owner: {name: `ann${n}`, phone: `PHONE-${n}`}}]);
  for (let n = 0; n < 7; n++) rows.push([`e${n}`, {team: 'east', subject: `printer offline zebra ${n}`, code: `EAST-CODE-${n}`, n: 100 + n}]);
  rows.push(['x0', {team: 'west-coast', subject: 'printer offline quokka', code: 'COAST-CODE-0', n: 200}]);
  rows.push(['x1', {subject: 'printer without a team yak', code: 'NONE-CODE-0', n: 201}]);
  const ndjson = rows.map(([id, doc]) => JSON.stringify({index: {_id: id}}) + '\n' + JSON.stringify(doc) + '\n').join('');
  const loaded = await send(tokens.admin, 'POST', '/tickets/_bulk', ndjson, {'content-type': 'application/x-ndjson'});
  assert.equal(loaded.body.errors, false);
  assert.equal((await send(tokens.admin, 'PUT', '/other/_doc/o1', {team: 'west', subject: 'elsewhere okapi', code: 'OTHER-CODE-0', n: 1})).status, 201);

  const ids = reply => reply.body.hits.hits.map(hit => hit._id).sort();
  const own = {west: ['w0', 'w1', 'w2', 'w3', 'w4'], east: ['e0', 'e1', 'e2', 'e3', 'e4', 'e5', 'e6']};
  for (const team of ['west', 'east']) {
    const bearer = tokens[team];
    // Every way of asking returns the team's documents and nothing else.
    const widening = [
      undefined,
      {},
      {query: {match_all: {}}},
      {query: {match: {subject: 'printer'}}},
      {query: {bool: {should: [{term: {team: 'east'}}, {term: {team: 'west'}}, {term: {team: 'west-coast'}}]}}},
      {query: {bool: {must_not: [{term: {team: team}}], should: [{match_all: {}}]}}, expect: []},
      {query: {range: {n: {gte: 0}}}},
      // Optional clauses alone still have to match once the condition joins them.
      {query: {bool: {should: [{term: {code: `${team.toUpperCase()}-CODE-1`}}, {term: {code: 'COAST-CODE-0'}}]}}, expect: [own[team][1]]},
      {query: {bool: {filter: [{range: {n: {gte: 0}}}], must: [{match: {subject: 'offline'}}]}}},
      {query: {terms: {team: ['east', 'west', 'west-coast']}}}
    ];
    for (const {expect, optional, ...body} of widening.map(body => body ?? {})) {
      for (const method of ['POST', 'GET']) {
        // fetch cannot send a body with GET, so GET covers the empty request.
        if (method === 'GET' && Object.keys(body).length > 0) continue;
        const sent = method === 'GET' ? undefined : {size: 100, ...body};
        const reply = await send(bearer, method, '/tickets/_search', sent);
        if (optional && reply.status === 400) continue;
        assert.equal(reply.status, 200, `${team} ${JSON.stringify(body)} ${reply.text}`);
        assert.deepEqual(ids(reply), sent ? (expect ?? own[team]) : (expect ?? own[team]).slice(0, ids(reply).length));
        assert.ok(ids(reply).every(id => own[team].includes(id)));
        // Scores would report term statistics of the whole index.
        assert.equal(reply.body.hits.max_score ?? null, null);
        assert.ok(reply.body.hits.hits.every(hit => hit._score === null));
        const counted = await send(bearer, method, '/tickets/_count', body.query ? {query: body.query} : undefined);
        assert.equal(counted.body.count, (expect ?? own[team]).length, `${team} count ${JSON.stringify(body)}`);
      }
    }
    // Words, codes and IDs that exist only for others never match.
    const foreign = team === 'west' ? ['zebra', 'EAST-CODE-3', 'e3'] : ['walrus', 'WEST-CODE-3', 'w3'];
    for (const query of [{match: {subject: foreign[0]}}, {term: {code: foreign[1]}}, {term: {_id: foreign[2]}},
      {match: {subject: 'quokka'}}, {match: {subject: 'yak'}}, {term: {team: 'west-coast'}}]) {
      const reply = await send(bearer, 'POST', '/tickets/_search', {query});
      if (reply.status === 400) continue;
      assert.deepEqual([reply.status, reply.body.hits.total.value, ids(reply)], [200, 0, []], JSON.stringify(query));
      assert.equal((await send(bearer, 'POST', '/tickets/_count', {query})).body.count, 0);
    }
    // Aggregations count the team's documents only, whatever they name.
    const first = team === 'west' ? 0 : 100;
    const size = own[team].length;
    const measured = await send(bearer, 'POST', '/tickets/_search', {size: 0, query: {match_all: {}}, aggs: {
      teams: {terms: {field: 'team', size: 100}, aggs: {codes: {cardinality: {field: 'code'}}}}, codes: {terms: {field: 'code', size: 100}},
      n: {stats: {field: 'n'}}, bands: {histogram: {field: 'n', interval: 100, min_doc_count: 0}},
      east: {filter: {term: {team: 'east'}}, aggs: {top: {max: {field: 'n'}}}}
    }});
    assert.equal(measured.status, 200, measured.text);
    const sums = measured.body.aggregations;
    assert.deepEqual(sums.teams.buckets, [{key: team, doc_count: size, codes: {value: size}}]);
    assert.deepEqual([sums.teams.sum_other_doc_count, sums.codes.sum_other_doc_count], [0, 0]);
    assert.deepEqual(sums.codes.buckets.map(row => row.key).sort(), own[team].map((_, n) => `${team.toUpperCase()}-CODE-${n}`));
    assert.deepEqual([sums.n.count, sums.n.min, sums.n.max], [size, first, first + size - 1]);
    assert.deepEqual(sums.bands.buckets.map(row => [row.key, row.doc_count]), [[first, size]]);
    assert.deepEqual([sums.east.doc_count, sums.east.top.value], team === 'east' ? [7, 106] : [0, null]);
    // Sorted pages walk the team's documents only.
    const walked = [];
    let after;
    for (;;) {
      const page = await send(bearer, 'POST', '/tickets/_search', {size: 2, sort: [{n: 'asc'}, {_id: 'asc'}], ...(after ? {search_after: after} : {})});
      assert.equal(page.status, 200, page.text);
      if (page.body.hits.hits.length === 0) break;
      walked.push(...ids(page));
      after = page.body.hits.hits.at(-1).sort;
    }
    assert.deepEqual(walked.sort(), own[team]);
    // By ID only the team's documents exist. Another one looks missing.
    const everything = [...rows, ['absent', null]];
    const mine = ([id]) => own[team].includes(id);
    for (const row of everything) {
      const [id, source] = row, shown = mine(row);
      const document = await send(bearer, 'GET', `/tickets/_doc/${id}`, undefined, {}, true);
      assert.deepEqual([document.status, document.body], shown ? [200, {_index: 'tickets', _id: id, found: true, _source: source}]
        : [404, {_index: 'tickets', _id: id, found: false}], `${team} ${id}`);
      const bare = await send(bearer, 'GET', `/tickets/_source/${id}`);
      assert.deepEqual([bare.status, shown ? bare.body : bare.body.error.type], shown ? [200, source] : [404, 'document_missing_exception'], `${team} ${id}`);
    }
    const hiddenIds = everything.filter(row => !mine(row)).map(([id]) => id);
    const errors = new Set();
    for (const id of hiddenIds) errors.add((await send(bearer, 'GET', `/tickets/_source/${id}`)).text);
    assert.equal(errors.size, 1);
    const several = await send(bearer, 'POST', '/tickets/_mget', {ids: everything.map(([id]) => id)}, {}, true);
    assert.deepEqual([several.status, several.body], [200, {docs: everything.map(row => mine(row)
      ? {_index: 'tickets', _id: row[0], found: true, _source: row[1]} : {_index: 'tickets', _id: row[0], found: false})}]);
    assert.equal((await send(bearer, 'POST', '/tickets/_mget', {ids: []})).status, 400);
    // Everything that could read beyond the matching documents is refused.
    const refused = [
      ['POST', '/tickets/_search', {aggs: {all: {global: {}, aggs: {teams: {terms: {field: 'team'}}}}}}],
      ['POST', '/tickets/_search', {aggs: {codes: {composite: {sources: [{code: {terms: {field: 'code'}}}]}}}}],
      ['POST', '/tickets/_search', {aggs: {teams: {terms: {field: 'team', include: 'e.*'}}}}],
      ['POST', '/tickets/_search', {suggest: {s: {text: 'zebr', term: {field: 'subject'}}}}],
      ['POST', '/tickets/_search', {query: {match_all: {}}, post_filter: {term: {team: 'east'}}}],
      ['POST', '/tickets/_search', {query: {match_all: {}}, highlight: {fields: {subject: {}}}}],
      ['POST', '/tickets/_search', {collapse: {field: 'team'}}],
      ['POST', '/tickets/_search', [{query: {match_all: {}}}]],
      ['POST', '/tickets/_search', {query: {prefix: {code: 'EAST'}}}], ['POST', '/tickets/_search', {query: {wildcard: {code: '*CODE*'}}}],
      ['POST', '/tickets/_search', {query: {regexp: {code: '.*'}}}], ['POST', '/tickets/_search', {query: {fuzzy: {subject: {value: 'zebr', fuzziness: 1}}}}],
      ['POST', '/tickets/_search', {query: {match: {subject: {query: 'zebr', fuzziness: 1}}}}],
      ['POST', '/tickets/_search', {query: {match_bool_prefix: {subject: 'ze'}}}],
      ['POST', '/tickets/_search', {query: {bool: {must: [{bool: {should: [{match_all: {}}]}}]}}}],
      ['POST', '/tickets/_search', {query: {has_child: {type: 'child', query: {term: {team: 'east'}}}}}],
      ['POST', '/tickets/_count', {query: {no_such_query: {team: 'east'}}}],
      ['POST', '/tickets/_search', '{"query":'],
      ['POST', '/tickets/_search?q=team:east'], ['GET', '/tickets/_search?size=100'], ['GET', '/tickets/_count?q=zebra'],
      ['POST', '/tickets/_search?search_pipeline=x', {}], ['POST', '/tickets/_search?scroll=1m', {}],
      ['POST', '/tickets/_count', {query: {match_all: {}}, size: 1}],
      ['GET', `/tickets/_doc/${own[team][0]}?routing=x`], ['GET', `/tickets/_source/${own[team][0]}?_source=team`], ['HEAD', `/tickets/_doc/${own[team][0]}`],
      ['POST', '/tickets/_mget', {docs: [{_index: 'tickets', _id: 'e0'}, {_index: 'tickets', _id: 'w0'}]}], ['GET', '/other/_doc/o1'], ['POST', '/tickets/_msearch', '{}\n{}\n'],
      ['POST', `/tickets/_explain/${own[team][0]}`, {query: {match_all: {}}}],
      ['GET', '/tickets/_mapping'], ['GET', '/tickets'], ['GET', '/tickets/_stats/docs'], ['POST', '/tickets/_analyze', {text: 'x'}],
      ['GET', '/other/_search'], ['POST', '/other/_count', {}], ['GET', '/_search'], ['GET', '/'], ['GET', '/_cat/indices'],
      ['GET', '/_rustsearch/replication'], ['POST', '/tickets/_pit?keep_alive=1m'],
      ['PUT', '/tickets/_doc/new', {team, subject: 'x', n: 1}], ['DELETE', `/tickets/_doc/${own[team][0]}`],
      ['POST', '/tickets/_bulk', '{}\n'], ['POST', '/tickets/_refresh'], ['DELETE', '/tickets']
    ];
    for (const [method, path, body] of refused) {
      const reply = await send(bearer, method, path, body);
      assert.equal(reply.status, 403, `${team} ${method} ${path} ${JSON.stringify(body)} returned ${reply.status}`);
      assert.equal(reply.text, '');
    }
    // A compressed body would hide the query from the wrapper.
    const packed = await send(bearer, 'POST', '/tickets/_search', gzipSync('{"query":{"match_all":{}}}'), {'content-encoding': 'gzip', 'content-type': 'application/json'});
    assert.equal(packed.status, 403);
    // An invalid query fails without showing anything of other documents.
    const invalid = await send(bearer, 'POST', '/tickets/_search', {query: {term: {team: {no_such_option: 'east'}}}});
    assert.equal(invalid.status, 400);
    assert.equal((await send(bearer, 'POST', '/tickets/_search', {size: -1})).status, 400);
    const big = await send(bearer, 'POST', '/tickets/_search', '{"query":{"match":{"subject":"' + 'a'.repeat(1100000) + '"}}}');
    assert.equal(big.status, 413);
  }
  // A view shows every document of the index with the listed fields only.
  {
    const all = await send(tokens.view, 'POST', '/tickets/_search', {size: 100, sort: [{n: 'asc'}]});
    assert.equal(all.status, 200, all.text);
    assert.deepEqual(ids(all), rows.map(([id]) => id).sort());
    assert.ok(all.body.hits.hits.every(hit => hit._score === null && Object.keys(hit._source).every(key => ['subject', 'n', 'owner'].includes(key))));
    assert.equal((await send(tokens.view, 'GET', '/tickets/_count')).body.count, rows.length);
    const zebras = {query: {bool: {should: [{match: {subject: 'zebra'}}]}}};
    assert.deepEqual(ids(await send(tokens.view, 'POST', '/tickets/_search', zebras)), own.east);
    assert.equal((await send(tokens.view, 'POST', '/tickets/_search', {query: {match: {subject: 'zebra'}}})).body.hits.max_score ?? null, null);
  }
  // Both grants with a field list measure the listed fields.
  for (const [bearer, names, highest] of [[tokens.masked, 5, 4], [tokens.view, 5, 201]]) {
    const reply = await send(bearer, 'POST', '/tickets/_search', {size: 0, aggs: {names: {terms: {field: 'owner.name'}}, top: {max: {field: 'n'}}}});
    assert.equal(reply.status, 200, reply.text);
    assert.deepEqual([reply.body.aggregations.names.buckets.length, reply.body.aggregations.top.value], [names, highest]);
  }
  // The view reads the same fields by ID. Its HEAD is refused, because the
  // length of a reply tells that of the hidden fields.
  {
    const shown = ([id, doc]) => [id, {subject: doc.subject, n: doc.n, ...(doc.owner ? {owner: {name: doc.owner.name}} : {})}];
    for (const [id, source] of rows.map(shown)) {
      assert.deepEqual((await send(tokens.view, 'GET', `/tickets/_doc/${id}`)).body, {_index: 'tickets', _id: id, found: true, _source: source});
      assert.deepEqual((await send(tokens.view, 'GET', `/tickets/_source/${id}`)).body, source);
    }
    const listed = await send(tokens.view, 'POST', '/tickets/_mget', {ids: [...rows.map(([id]) => id), 'absent']});
    assert.deepEqual(listed.body, {docs: [...rows.map(shown).map(([_id, _source]) => ({_index: 'tickets', _id, found: true, _source})),
      {_index: 'tickets', _id: 'absent', found: false}]});
    assert.deepEqual([(await send(tokens.view, 'GET', '/tickets/_doc/absent')).status, (await send(tokens.view, 'GET', '/tickets/_source/absent')).status], [404, 404]);
    for (const path of ['/tickets/_doc/w0', '/tickets/_source/w0']) {
      const head = await fetch(`http://127.0.0.1:${port}${path}`, {method: 'HEAD', headers: {authorization: `Bearer ${tokens.view}`}, signal: AbortSignal.timeout(20000)});
      assert.deepEqual([head.status, Number(head.headers.get('content-length') ?? 0)], [403, 0], path);
    }
    // Reading by ID does not wait for anything a search would.
    assert.equal((await send(tokens.admin, 'PUT', '/tickets/_doc/late', {subject: 'late', code: 'LATE-CODE-1', team: 'east', n: 300})).status, 201);
    assert.deepEqual((await send(tokens.view, 'GET', '/tickets/_source/late')).body, {subject: 'late', n: 300});
    assert.equal((await send(tokens.admin, 'DELETE', '/tickets/_doc/late')).status, 200);
  }
  // A grant with a field list accepts no query or sort that names another
  // field. The filtered token sees its own documents, the view sees all.
  for (const bearer of [tokens.masked, tokens.view]) {
    const hidden = [
      ['/tickets/_search', {query: {term: {code: 'WEST-CODE-1'}}}], ['/tickets/_count', {query: {term: {team: 'west'}}}],
      ['/tickets/_search', {query: {term: {'owner.phone': 'PHONE-1'}}}], ['/tickets/_search', {query: {multi_match: {query: 'WEST-CODE-1'}}}],
      ['/tickets/_count', {query: {bool: {must_not: [{term: {'owner.phone': 'PHONE-1'}}]}}}], ['/tickets/_search', {sort: [{code: 'asc'}]}],
      ['/tickets/_search', {aggs: {codes: {terms: {field: 'code'}}}}], ['/tickets/_search', {highlight: {fields: {code: {}}}}],
      ['/tickets/_search', {aggs: {names: {terms: {field: 'owner.name'}, aggs: {codes: {cardinality: {field: 'code'}}}}}}],
      ['/tickets/_search', {aggs: {one: {filter: {term: {'owner.phone': 'PHONE-1'}}}}}],
      ['/tickets/_search', {query: {prefix: {subject: 'ze'}}}], ['/tickets/_validate/query', {}], ['/tickets/_field_caps?fields=*'],
      ['/tickets/_mget', {docs: [{_index: 'other', _id: 'o1'}]}], ['/tickets/_mget?_source=true', {ids: ['w0']}], ['/other/_mget', {ids: ['o1']}],
      ['/tickets/_doc/w0', {subject: 'x'}], ['/tickets/_update/w0', {doc: {subject: 'x'}}],
      ['/tickets/_explain/w0', {query: {match_all: {}}}], ['/other/_search', {}], ['/tickets/_search?size=1', {}]
    ];
    for (const [path, body] of hidden) {
      const reply = await send(bearer, 'POST', path, body);
      assert.deepEqual([reply.status, reply.text], [403, ''], `${path} ${JSON.stringify(body)}`);
    }
    for (const path of ['/tickets/_mapping', '/tickets', '/other/_search', '/other/_doc/o1', '/other/_source/o1',
      '/tickets/_doc/w0?_source=code', '/tickets/_source/w0?_source_includes=code', '/tickets/_doc/w0/_source', '/tickets/_termvectors/w0']) {
      assert.equal((await send(bearer, 'GET', path)).status, 403, path);
    }
  }
  {
    const bearer = tokens.masked;
    const all = await send(bearer, 'POST', '/tickets/_search', {size: 100, sort: [{n: 'asc'}]});
    assert.equal(all.status, 200, all.text);
    assert.deepEqual(all.body.hits.hits.map(hit => [hit._id, hit._source]),
      own.west.map((id, n) => [id, {subject: `printer offline walrus ${n}`, n, owner: {name: `ann${n}`}}]));
    assert.equal((await send(bearer, 'GET', '/tickets/_count')).body.count, 5);
    for (const [body, expect] of [
      [{query: {match: {subject: 'walrus'}}}, own.west],
      [{query: {term: {'owner.name': 'ann3'}}}, ['w3']],
      [{query: {multi_match: {query: 'walrus', fields: ['subject']}}}, own.west],
      [{query: {bool: {filter: [{range: {n: {gte: 3}}}], must_not: [{term: {'owner.name': 'ann4'}}]}}}, ['w3']],
      [{query: {term: {_id: 'w2'}}}, ['w2']],
      [{query: {term: {_id: 'e2'}}}, []],
      [{query: {match: {subject: 'zebra'}}}, []]
    ]) {
      const reply = await send(bearer, 'POST', '/tickets/_search', {size: 100, ...body});
      assert.equal(reply.status, 200, `${JSON.stringify(body)} ${reply.text}`);
      assert.deepEqual(ids(reply), expect, JSON.stringify(body));
      assert.ok(reply.body.hits.hits.every(hit => Object.keys(hit._source).every(key => ['subject', 'n', 'owner'].includes(key))));
      assert.equal((await send(bearer, 'POST', '/tickets/_count', {query: body.query})).body.count, expect.length);
    }
    // Asking for a hidden field returns the hit without it.
    for (const wanted of [['code'], ['code', 'n'], {includes: ['owner', 'subject']}, {excludes: ['n']}, true]) {
      const reply = await send(bearer, 'POST', '/tickets/_search', {size: 1, sort: [{n: 'asc'}], _source: wanted});
      assert.equal(reply.status, 200, reply.text);
      const source = reply.body.hits.hits[0]._source ?? {};
      assert.ok(!('code' in source) && !('team' in source) && !('phone' in (source.owner ?? {})), JSON.stringify(source));
    }
    // A query or sort on a hidden field would reveal its value.
    const hidden = [
      ['/tickets/_search', {query: {term: {code: 'WEST-CODE-1'}}}], ['/tickets/_count', {query: {term: {code: 'WEST-CODE-1'}}}],
      ['/tickets/_search', {query: {term: {'owner.phone': 'PHONE-1'}}}], ['/tickets/_count', {query: {range: {code: {gte: 'WEST-CODE-3'}}}}],
      ['/tickets/_search', {query: {term: {team: 'west'}}}], ['/tickets/_search', {query: {terms: {code: ['WEST-CODE-1']}}}],
      ['/tickets/_search', {query: {match: {code: 'WEST-CODE-1'}}}], ['/tickets/_search', {query: {multi_match: {query: 'WEST-CODE-1'}}}],
      ['/tickets/_search', {query: {multi_match: {query: 'WEST-CODE-1', fields: ['subject', 'code']}}}],
      ['/tickets/_search', {query: {multi_match: {query: 'WEST-CODE-1', fields: ['*']}}}],
      ['/tickets/_search', {query: {bool: {must: [{match_all: {}}], filter: [{term: {code: 'WEST-CODE-1'}}]}}}],
      ['/tickets/_count', {query: {bool: {must_not: [{term: {'owner.phone': 'PHONE-1'}}]}}}],
      ['/tickets/_search', {sort: [{code: 'asc'}]}], ['/tickets/_search', {sort: [{n: 'asc'}, {'owner.phone': 'desc'}]}],
      ['/tickets/_search', {sort: ['code']}], ['/tickets/_search', {aggs: {codes: {terms: {field: 'code'}}}}],
      ['/tickets/_search', {highlight: {fields: {code: {}}}}]
    ];
    for (const [path, body] of hidden) {
      const reply = await send(bearer, 'POST', path, body);
      assert.equal(reply.status, 403, `masked ${path} ${JSON.stringify(body)} returned ${reply.status}`);
      assert.equal(reply.text, '');
    }
    // By ID it gets the listed fields of its own documents.
    const masked = {subject: 'printer offline walrus 0', n: 0, owner: {name: 'ann0'}};
    assert.deepEqual((await send(bearer, 'GET', '/tickets/_doc/w0')).body, {_index: 'tickets', _id: 'w0', found: true, _source: masked});
    assert.deepEqual((await send(bearer, 'GET', '/tickets/_source/w0')).body, masked);
    assert.deepEqual((await send(bearer, 'POST', '/tickets/_mget', {ids: ['e0', 'w0', 'w0']}, {}, true)).body.docs.map(row => row._source ?? row.found), [false, masked, masked]);
    assert.deepEqual([(await send(bearer, 'GET', '/tickets/_doc/e0', undefined, {}, true)).status, (await send(bearer, 'GET', '/tickets/_source/x0')).status], [404, 404]);
    for (const [method, path] of [['HEAD', '/tickets/_doc/w0'], ['HEAD', '/tickets/_source/w0'], ['GET', '/tickets/_mapping'], ['GET', '/other/_search']]) {
      assert.equal((await send(bearer, method, path)).status, 403);
    }
  }
  // An edit grant sees what a view sees and changes only that.
  {
    const whole = {team: 'east', subject: 'before', code: 'EDIT-CODE-1', n: 500, owner: {name: 'old', phone: 'PHONE-EDIT'}};
    const stored = async id => (await send(tokens.admin, 'GET', `/tickets/_source/${id}`)).body;
    assert.equal((await send(tokens.admin, 'PUT', '/tickets/_doc/edited', whole)).status, 201);
    const change = (id, doc) => send(tokens.edit, 'POST', `/tickets/_update/${id}`, {doc});
    assert.deepEqual((await send(tokens.edit, 'GET', '/tickets/_source/edited')).body, {subject: 'before', n: 500, owner: {name: 'old'}});
    const done = await change('edited', {subject: 'after', owner: {name: 'new'}});
    assert.deepEqual([done.status, done.body], [200, {_index: 'tickets', _id: 'edited', result: 'updated'}]);
    const expected = {...whole, subject: 'after', owner: {name: 'new', phone: 'PHONE-EDIT'}};
    assert.deepEqual(await stored('edited'), expected);
    for (const doc of [{code: 'x'}, {team: 'west'}, {subject: 'x', team: 'west'}, {owner: {phone: 'x'}}, {owner: {}}, {owner: null}, {owner: 'x'}, {'owner.phone': 'x'}, {}]) {
      assert.equal((await change('edited', doc)).status, 403, JSON.stringify(doc));
    }
    for (const [method, path, body] of [['PUT', '/tickets/_doc/edited', {subject: 'x'}], ['POST', '/tickets/_doc/edited', {subject: 'x'}], ['POST', '/tickets/_doc/edited', {doc: {subject: 'x'}}], ['DELETE', '/tickets/_doc/edited'],
      ['PUT', '/tickets/_create/fresh', {subject: 'x'}], ['POST', '/tickets/_bulk', '{"delete":{"_id":"edited"}}\n'], ['POST', '/tickets/_update_by_query', {query: {match_all: {}}}],
      ['POST', '/tickets/_update/edited?if_seq_no=0&if_primary_term=1', {doc: {subject: 'x'}}], ['POST', '/tickets/_update/edited', {doc: {subject: 'x'}, doc_as_upsert: true}],
      ['POST', '/tickets/_update/edited', {script: {source: 'ctx._source.n += params.delta', params: {delta: 1}}}], ['POST', '/other/_update/o1', {doc: {subject: 'x'}}]]) {
      assert.equal((await send(tokens.edit, method, path, body)).status, 403, `${method} ${path}`);
    }
    assert.equal((await change('absent', {subject: 'x'})).status, 404);
    assert.equal((await change('edited', {n: 'no number'})).status, 400);
    assert.deepEqual(await stored('edited'), expected);
    // A list above a listed field holds hidden fields, so it is not replaced.
    const listed = {subject: 'list', n: 1, owner: [{name: 'a', phone: 'PHONE-EDIT'}, {name: 'b'}]};
    assert.equal((await send(tokens.admin, 'PUT', '/tickets/_doc/listed', listed)).status, 201);
    assert.equal((await change('listed', {owner: {name: 'x'}})).status, 400);
    assert.deepEqual(await stored('listed'), listed);
    // Concurrent changes by both keep each other's fields.
    const series = async write => {
      for (let n = 0; n < 20; n++) assert.equal((await write(n)).status, 200);
    };
    await Promise.all([series(n => change('edited', {n})),
      series(n => send(tokens.admin, 'POST', '/tickets/_update/edited', {doc: {owner: {phone: `PHONE-EDIT-${n}`}}}))]);
    const after = await stored('edited');
    assert.deepEqual(after, {...expected, n: 19, owner: {name: 'new', phone: 'PHONE-EDIT-19'}});
    for (const id of ['edited', 'listed']) assert.equal((await send(tokens.admin, 'DELETE', `/tickets/_doc/${id}`)).status, 200);
  }
  // With a condition it changes documents of its own team only, and a foreign
  // one answers exactly like a missing one.
  {
    const stored = async id => (await send(tokens.admin, 'GET', `/tickets/_source/${id}`)).body;
    const change = (id, doc, bearer = tokens.westEdit) => send(bearer, 'POST', `/tickets/_update/${id}`, {doc});
    const kept = {code: 'EDIT-CODE-2', owner: {name: 'old', phone: 'PHONE-EDIT'}};
    for (const [id, team] of [['mine', 'west'], ['theirs', 'east'], ['teamless', undefined]]) {
      assert.equal((await send(tokens.admin, 'PUT', `/tickets/_doc/${id}`, {team, subject: 'before', n: 500, ...kept})).status, 201);
    }
    const done = await change('mine', {subject: 'after', owner: {name: 'new'}});
    assert.deepEqual([done.status, done.body], [200, {_index: 'tickets', _id: 'mine', result: 'updated'}]);
    const mine = {team: 'west', subject: 'after', n: 500, code: kept.code, owner: {name: 'new', phone: 'PHONE-EDIT'}};
    assert.deepEqual(await stored('mine'), mine);
    const absent = await change('nowhere', {subject: 'x'});
    assert.equal(absent.status, 404);
    for (const id of ['theirs', 'teamless']) {
      const before = await stored(id);
      // Not even a change that would fail on its own document tells them apart.
      for (const doc of [{subject: 'x'}, {n: 'no number'}]) {
        const reply = await change(id, doc);
        assert.deepEqual([reply.status, reply.text], [404, absent.text], id);
      }
      assert.deepEqual(await stored(id), before);
    }
    for (const doc of [{team: 'east'}, {subject: 'x', team: 'east'}, {'team.keyword': 'east'}, {team: null}, {code: 'x'}]) {
      assert.equal((await change('mine', doc)).status, 403, JSON.stringify(doc));
    }
    for (const [method, path, body] of [['PUT', '/tickets/_doc/mine', {subject: 'x'}], ['DELETE', '/tickets/_doc/mine'], ['POST', '/tickets/_update/mine?if_seq_no=0&if_primary_term=1', {doc: {subject: 'x'}}],
      ['POST', '/tickets/_update/new', {doc: {subject: 'x'}, doc_as_upsert: true}], ['POST', '/tickets/_bulk', '{"delete":{"_id":"mine"}}\n']]) {
      assert.equal((await send(tokens.westEdit, method, path, body)).status, 403, `${method} ${path}`);
    }
    // A condition on a field without a mapping covers nothing.
    assert.ok([400, 404].includes((await change('mine', {subject: 'x'}, tokens.lost)).status));
    assert.deepEqual(await stored('mine'), mine);
    // It reads what the matching filter reads.
    const query = {sort: [{n: 'asc'}, {_id: 'asc'}], size: 100};
    assert.deepEqual((await send(tokens.westEdit, 'POST', '/tickets/_search', query)).body.hits, (await send(tokens.masked, 'POST', '/tickets/_search', query)).body.hits);
    // While a document changes teams, no change lands on the other team's.
    let moving = true, landed = 0, missed = 0;
    const move = async () => {
      for (let n = 0; n < 80; n++) {
        const team = n % 2 ? 'west' : 'east';
        assert.equal((await send(tokens.admin, 'PUT', '/tickets/_doc/mine', {team, subject: 'fresh', n: 1})).status, 200);
        const now = await stored('mine');
        assert.ok(team === 'west' || now.subject === 'fresh', 'a change reached a document of the other team');
      }
      moving = false;
    };
    const write = async () => {
      while (moving) {
        const {status} = await change('mine', {subject: 'mine'});
        assert.ok([200, 404].includes(status));
        status === 200 ? landed++ : missed++;
      }
    };
    await Promise.all([move(), write(), write()]);
    assert.ok(landed > 0 && missed > 0, `${landed} landed, ${missed} missed`);
    for (const id of ['mine', 'theirs', 'teamless']) assert.equal((await send(tokens.admin, 'DELETE', `/tickets/_doc/${id}`)).status, 200);
  }
  // A document that changes teams is never shown with the other team's text.
  {
    let writing = true, shown = 0;
    const move = async () => {
      for (let n = 0; n < 60; n++) {
        const team = n % 2 ? 'east' : 'west';
        assert.ok((await send(tokens.admin, 'PUT', '/tickets/_doc/moving', {team, subject: `moving ${team}`, n: 400})).status < 300);
      }
      writing = false;
    };
    const read = async team => {
      while (writing) {
        for (const path of ['/tickets/_doc/moving', '/tickets/_source/moving']) {
          const reply = await send(tokens[team], 'GET', path);
          assert.ok([200, 404].includes(reply.status), reply.text);
          if (reply.status === 200) {
            assert.equal((reply.body._source ?? reply.body).subject, `moving ${team}`);
            shown++;
          }
        }
      }
    };
    await Promise.all([move(), read('west'), read('east')]);
    assert.ok(shown > 0);
    assert.equal((await send(tokens.admin, 'DELETE', '/tickets/_doc/moving')).status, 200);
  }
  // A grant on an unmapped field fails closed.
  for (const id of ['w0', 'e0', 'absent']) assert.ok([400, 404].includes((await send(tokens.unmapped, 'GET', `/tickets/_doc/${id}`, undefined, {}, true)).status), id);
  const unmapped = await send(tokens.unmapped, 'POST', '/tickets/_search', {});
  assert.ok(unmapped.status === 400 || (unmapped.status === 200 && unmapped.body.hits.hits.length === 0), unmapped.text);
  const counted = await send(tokens.unmapped, 'GET', '/tickets/_count');
  assert.ok(counted.status === 400 || counted.body.count === 0);
  // Nothing a filtered token received mentions another team's documents.
  const secrets = {
    [tokens.west]: ['zebra', 'EAST-CODE', '"e0"', '"e6"', 'quokka', 'COAST-CODE', 'yak', 'NONE-CODE', 'okapi', 'OTHER-CODE'],
    [tokens.east]: ['walrus', 'WEST-CODE', '"w0"', '"w4"', 'quokka', 'COAST-CODE', 'yak', 'NONE-CODE', 'okapi', 'OTHER-CODE'],
    [tokens.unmapped]: ['zebra', 'walrus', 'quokka', 'yak', 'okapi', '-CODE-'],
    [tokens.view]: ['-CODE-', 'PHONE-', 'team"', 'okapi'],
    [tokens.edit]: ['-CODE-', 'PHONE-', 'team"', 'okapi', '_version', '_seq_no'],
    [tokens.westEdit]: ['-CODE-', 'PHONE-', 'team', 'zebra', '"e0"', 'quokka', 'yak', 'okapi', '_version', '_seq_no'],
    [tokens.masked]: ['-CODE-', 'PHONE-', 'team', 'zebra', '"e0"', 'quokka', 'yak', 'okapi']
  };
  let checked = 0;
  for (const {bearer, text} of seen) {
    for (const secret of secrets[bearer] ?? []) {
      assert.ok(!text.includes(secret), `a filtered response contained ${secret}`);
      checked++;
    }
    for (const value of Object.values(tokens)) assert.ok(!text.includes(value));
  }
  // The grant changes nothing for other roles.
  assert.equal((await send(tokens.reader, 'POST', '/tickets/_search', {size: 100, aggs: {teams: {terms: {field: 'team'}}}})).body.hits.total.value, 14);
  assert.equal((await send(tokens.admin, 'GET', '/tickets/_count')).body.count, 14);
  console.log(`Filtered search grant passed: ${seen.length} responses for 8 limited tokens, ${checked} checks for foreign content, every other route refused`);
} finally {
  child?.kill('SIGKILL');
  rmSync(root, {recursive: true, force: true});
}
