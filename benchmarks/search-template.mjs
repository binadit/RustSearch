// Search templates on one or more disposable loopback servers. Creates and
// removes one random index and one random stored template on each.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/search-template.mjs PORT [PORT ...]');
for (const port of ports) assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);

const source = '{"size":{{size}}{{^size}}10{{/size}},"sort":[{"n":"asc"}],"query":{"bool":{"must":{"match":{"subject":"{{words}}"}}'
  + '{{#filter}},"filter":{"terms":{"team":{{#toJson}}filter.teams{{/toJson}}}}{{/filter}}}}}';
// The text around the tags and what must come out of it.
const texts = [
  ['{{word}}|{{n}}|{{yes}}|{{deep.er.v}}', 'a|7|true|x'],
  ['[{{absent}}{{nil}}{{deep.absent}}]', '[]'],
  ['{{list.1}}|{{rows.0.k}}', 'y|p'],
  ['{{#yes}}a{{/yes}}{{#no}}b{{/no}}{{#absent}}c{{/absent}}{{#none}}d{{/none}}{{#empty}}e{{/empty}}', 'a'],
  ['{{^yes}}a{{/yes}}{{^no}}b{{/no}}{{^absent}}c{{/absent}}{{^none}}d{{/none}}{{^empty}}e{{/empty}}', 'bcde'],
  ['{{#list}}<{{.}}>{{/list}}', '<x><y>'],
  ['{{#rows}}{{k}}{{n}};{{/rows}}', 'p7;q8;'],
  ['{{#zero}}present{{/zero}}', 'present'],
  ['{{#join}}list{{/join}}', 'x,y'],
  ['a{{! a comment }}b', 'ab'],
  ['{{quoted}}', 'say "hi" \\ \n end']
];
const values = {word: 'a', n: 7, yes: true, no: false, nil: null, zero: 0, empty: '', none: [], list: ['x', 'y'],
  deep: {er: {v: 'x'}}, rows: [{k: 'p'}, {k: 'q', n: 8}], quoted: 'say "hi" \\ \n end'};

async function probe(port) {
  const index = 'template-' + randomUUID(), id = 'find-' + randomUUID();
  async function send(method, path, body, expected = 200) {
    const lines = typeof body === 'string';
    const response = await fetch(`http://127.0.0.1:${port}${path}`, {
      method, redirect: 'error', signal: AbortSignal.timeout(15000),
      headers: {'content-type': lines ? 'application/x-ndjson' : 'application/json'}, body: lines ? body : JSON.stringify(body)
    });
    const text = await response.text();
    assert.equal(response.status, expected, `${method} ${path.replace(index, 'INDEX').replace(id, 'ID')} returned ${response.status}`);
    return JSON.parse(text);
  }
  const ids = reply => reply.hits.hits.map(hit => hit._id);
  await send('PUT', '/' + index, {mappings: {properties: {team: {type: 'keyword'}, subject: {type: 'text'}, n: {type: 'long'}}}});
  try {
    for (const [n, team, subject] of [[1, 'west', 'printer offline'], [2, 'west', 'printer ready'], [3, 'east', 'printer offline']]) {
      await send('PUT', `/${index}/_doc/${n}?refresh=true`, {team, subject, n}, 201);
    }
    await send('GET', '/_scripts/' + id, undefined, 404);
    assert.equal((await send('PUT', '/_scripts/' + id, {script: {lang: 'mustache', source}})).acknowledged, true);
    const stored = await send('GET', '/_scripts/' + id);
    assert.deepEqual([stored._id, stored.found, stored.script.lang, stored.script.source], [id, true, 'mustache', source]);
    const cases = [[{words: 'printer'}, ['1', '2', '3']], [{words: 'printer', size: 1}, ['1']], [{words: 'offline', filter: {teams: ['east']}}, ['3']],
      [{words: 'printer', filter: {teams: ['west', 'none']}}, ['1', '2']], [{words: 'ready"}}]'}, ['2']], [{words: 'absent'}, []]];
    let lines = '', named = '';
    for (const [params, expected] of cases) {
      assert.deepEqual(ids(await send('POST', `/${index}/_search/template`, {id, params})), expected);
      assert.deepEqual(ids(await send('POST', `/${index}/_search/template`, {source, params})), expected);
      const {template_output: plain} = await send('POST', '/_render/template/' + id, {params});
      assert.deepEqual((await send('POST', '/_render/template', {source, params})).template_output, plain);
      assert.deepEqual(ids(await send('POST', `/${index}/_search`, plain)), expected);
      lines += `{}\n${JSON.stringify({id, params})}\n`;
      named += `${JSON.stringify({index})}\n${JSON.stringify({source, params})}\n`;
    }
    for (const [path, body] of [[`/${index}/_msearch/template`, lines], ['/_msearch/template', named]]) {
      const {responses} = await send('POST', path, body);
      assert.deepEqual(responses.map(ids), cases.map(([, expected]) => expected));
    }
    const object = {source: {query: {term: {team: '{{team}}'}}, sort: [{n: 'asc'}]}, params: {team: 'west'}};
    assert.deepEqual(ids(await send('POST', `/${index}/_search/template`, object)), ['1', '2']);
    for (const [text, expected] of texts) {
      const reply = await send('POST', '/_render/template', {source: `{"text":"${text}"}`, params: values});
      assert.deepEqual(reply.template_output, {text: expected}, text);
    }
    const lists = await send('POST', '/_render/template', {source: '{"a":{{#toJson}}rows{{/toJson}},"b":{{#toJson}}deep{{/toJson}}}', params: values});
    assert.deepEqual(lists.template_output, {a: values.rows, b: values.deep});
    await send('POST', `/${index}/_search/template`, {id: id + '-absent'}, 404);
    await send('PUT', '/_scripts/' + id, {script: {lang: 'mustache', source: '{"size":0}'}});
    assert.deepEqual(ids(await send('POST', `/${index}/_search/template`, {id})), []);
    assert.equal((await send('DELETE', '/_scripts/' + id)).acknowledged, true);
    await send('DELETE', '/_scripts/' + id, undefined, 404);
    console.log(`${port} search templates passed: ${cases.length} searches in 6 forms and ${texts.length + 1} renderings`);
  } finally {
    await fetch(`http://127.0.0.1:${port}/_scripts/${id}`, {method: 'DELETE', signal: AbortSignal.timeout(15000)});
    await send('DELETE', '/' + index);
  }
}
for (const port of ports) await probe(port);
