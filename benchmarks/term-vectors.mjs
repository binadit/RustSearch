// Idle disposable loopback servers only. The same expectations must pass on
// RustSearch and on the OpenSearch 3.9.0 reference.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/term-vectors.mjs PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port) <= 65535);
  const name = 'terms-' + randomUUID();
  async function send(method, path, body) {
    const response = await fetch('http://127.0.0.1:' + port + path, {
      method, redirect: 'error', signal: AbortSignal.timeout(30000),
      headers: body ? {'Content-Type': 'application/json'} : {}, body: body && JSON.stringify(body)
    });
    return {status: response.status, data: await response.json()};
  }
  assert.equal((await send('PUT', '/' + name, {settings: {number_of_shards: 1, number_of_replicas: 0},
    mappings: {properties: {t: {type: 'text'}, k: {type: 'keyword'}, n: {type: 'long'}}}})).status, 200);
  let answers = 0;
  try {
    const texts = ['Red bike RED', 'a blue bike, 42 gears', 'caf\u00e9 \u{20000} red', 'blue'];
    for (const [id, t] of texts.entries()) assert.equal((await send('PUT', `/${name}/_doc/${id}?refresh=true`, {t, k: id < 3 ? 'Same' : 'other', n: id})).status, 201);
    // Count everything here, independently of either server.
    const words = text => [...text.matchAll(/[\p{L}\p{N}]+/gu)].map((match, position) => ({term: match[0].toLowerCase(),
      place: {position, start_offset: match.index, end_offset: match.index + match[0].length}}));
    const all = texts.map(words);
    const count = term => all.flat().filter(word => word.term === term).length;
    const statistics = {sum_doc_freq: all.reduce((sum, list) => sum + new Set(list.map(word => word.term)).size, 0), doc_count: texts.length, sum_ttf: all.flat().length};
    const terms = (list, extra) => {
      const out = {};
      for (const {term, place} of list) {
        out[term] ??= {...(extra ? {doc_freq: all.filter(words => words.some(word => word.term === term)).length, ttf: count(term)} : {}), term_freq: 0, tokens: []};
        out[term].term_freq++;
        out[term].tokens.push(place);
      }
      return out;
    };
    const ask = async (method, path, body) => {
      const reply = await send(method, path, body);
      assert.equal(reply.status, 200, JSON.stringify(reply.data));
      assert.equal(typeof reply.data.took, 'number');
      delete reply.data.took;
      answers++;
      return reply.data;
    };
    for (const [id, list] of all.entries()) {
      assert.deepEqual(await ask('GET', `/${name}/_termvectors/${id}?fields=t,n,absent`),
        {_index: name, _id: String(id), _version: 1, found: true, term_vectors: {t: {field_statistics: statistics, terms: terms(list)}}});
      assert.deepEqual((await ask('POST', `/${name}/_termvectors/${id}`, {fields: ['t'], term_statistics: true, field_statistics: false})).term_vectors,
        {t: {terms: terms(list, true)}});
    }
    assert.deepEqual((await ask('GET', `/${name}/_termvectors/1?fields=k&term_statistics=true`)).term_vectors, {k: {field_statistics: {sum_doc_freq: 4, doc_count: 4, sum_ttf: 4},
      terms: {Same: {doc_freq: 3, ttf: 3, term_freq: 1, tokens: [{position: 0, start_offset: 0, end_offset: 4}]}}}});
    assert.deepEqual((await ask('GET', `/${name}/_termvectors/0?fields=t&positions=false&offsets=false&field_statistics=false`)).term_vectors,
      {t: {terms: {bike: {term_freq: 1}, red: {term_freq: 2}}}});
    assert.deepEqual((await ask('GET', `/${name}/_termvectors/0?fields=t&offsets=false&field_statistics=false`)).term_vectors.t.terms.red, {term_freq: 2, tokens: [{position: 0}, {position: 2}]});
    assert.deepEqual(await ask('GET', `/${name}/_termvectors/9?fields=t`), {_index: name, _id: '9', _version: 0, found: false});
    const supplied = await ask('POST', `/${name}/_termvectors`, {doc: {t: 'red car'}, fields: ['t']});
    assert.deepEqual([supplied.found, supplied.term_vectors], [true, {t: {field_statistics: statistics, terms: terms(words('red car'))}}]);
    const plain = async (path, body) => {
      const reply = await send('POST', path, body);
      assert.equal(reply.status, 200, JSON.stringify(reply.data));
      for (const row of reply.data.docs) if (!row.error) { assert.equal(typeof row.took, 'number'); delete row.took; }
      answers++;
      return reply.data;
    };
    const row = (id, extra = {}) => ({_index: name, _id: String(id), _version: 1, found: true, term_vectors: {t: {terms: terms(all[id])}}, ...extra});
    // OpenSearch returns the rows of ids in an order of its own.
    const listed = (await plain(`/${name}/_mtermvectors`, {ids: ['2', '9', '0'], parameters: {fields: ['t'], field_statistics: false}})).docs;
    assert.deepEqual(listed.sort((a, b) => a._id - b._id), [row(0), row(2), {_index: name, _id: '9', _version: 0, found: false}]);
    const mixed = (await plain('/_mtermvectors', {docs: [{_index: name, _id: '1', fields: ['t'], field_statistics: false},
      {_index: 'absent-' + name, _id: '1', fields: ['t']}, {_index: name, _id: '3', fields: ['t']}]})).docs;
    assert.deepEqual([mixed[0], mixed[2]], [row(1), row(3, {term_vectors: {t: {field_statistics: statistics, terms: terms(all[3])}}})]);
    assert.deepEqual([mixed[1]._index, mixed[1]._id, mixed[1].error.type], ['absent-' + name, '1', 'index_not_found_exception']);
    // A known difference: OpenSearch makes an emoji a term and RustSearch does not.
    const reference = (await send('GET', '/')).data.version.distribution === 'opensearch' && !(await send('GET', '/_rustsearch/replication')).data.role;
    const emoji = await ask('POST', `/${name}/_termvectors`, {doc: {t: 'red \u{1f6b2} car'}, fields: ['t'], field_statistics: false});
    assert.deepEqual([Object.keys(emoji.term_vectors.t.terms).sort(), emoji.term_vectors.t.terms.car.tokens],
      [reference ? ['car', 'red', '\u{1f6b2}'] : ['car', 'red'], [{position: reference ? 2 : 1, start_offset: 7, end_offset: 10}]]);
    const missing = await send('GET', `/absent-${name}/_termvectors/1?fields=t`);
    assert.deepEqual([missing.status, missing.data.error.type], [404, 'index_not_found_exception']);
  } finally {
    assert.equal((await send('DELETE', '/' + name)).status, 200);
  }
  console.log(port, `term vectors passed: ${answers} answers equal to counts made from the texts`);
}
