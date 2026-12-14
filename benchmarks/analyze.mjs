// Fixed common cases only. RustSearch's default Tantivy tokenizer and the
// OpenSearch standard analyzer have different punctuation and long-term rules.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {request} from 'node:http';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/analyze.mjs PORT [SECOND_PORT]');
const token = (text, start, end, position, type = '<ALPHANUM>') =>
  ({token: text, start_offset: start, end_offset: end, type, position});
const raw = 'Café 🐱 0001';
const cases = [
  [{text: 'Rust Search'}, [token('rust', 0, 4, 0), token('search', 5, 11, 1)]],
  [{text: ' Café 2026', analyzer: 'standard'}, [token('café', 1, 5, 0), token('2026', 6, 10, 1, '<NUM>')]],
  [{text: 'A-42', analyzer: 'default'}, [token('a', 0, 1, 0), token('42', 2, 4, 1, '<NUM>')]],
  [{text: 'MÜNCHEN, NL', field: 'title'}, [token('münchen', 0, 7, 0), token('nl', 9, 11, 1)]],
  [{text: '𐐀 test', field: 'title'}, [token('𐐨', 0, 2, 0), token('test', 3, 7, 1)]],
  [{text: raw, field: 'code'}, [token(raw, 0, raw.length, 0, 'word')]],
  [{text: raw, analyzer: 'keyword'}, [token(raw, 0, raw.length, 0, 'word')]],
  [{text: '', field: 'title'}, []],
  [{text: '', field: 'code'}, [token('', 0, 0, 0, 'word')]]
];

const globalCases = [
  ...cases.filter(([input]) => !('field' in input)),
  [{text: '𐐀 Café', analyzer: 'standard'}, [token('𐐨', 0, 2, 0), token('café', 3, 7, 1)]],
  [{text: ''}, []],
  [{text: '', analyzer: 'keyword'}, [token('', 0, 0, 0, 'word')]]
];
const rejected = [{}, {text:'abc',field:'title'}, {text:'abc',analyzer:'unknown_analyzer'}];

for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(+port <= 65535);
  const base = '/analyze-' + randomUUID();
  function call(method, path, input, status = 200, prefix = base) {
    const body = input ? JSON.stringify(input) : '';
    return new Promise((resolve, reject) => {
      const req = request({hostname:'127.0.0.1', port, path:prefix + path, method,
        signal:AbortSignal.timeout(15000), headers:{
          'Content-Type':'application/json','Content-Length':Buffer.byteLength(body)
        }}, res => {
        let data = '';
        res.setEncoding('utf8');
        res.on('data', chunk => data += chunk);
        res.on('error', reject);
        res.on('end', () => {
          try {
            assert.equal(res.statusCode, status, method + ' ' + path + ' ' + data.slice(0,200));
            resolve(JSON.parse(data));
          } catch (error) { reject(error); }
        });
      });
      req.on('error', reject);
      req.end(body);
    });
  }
  for (const method of ['GET','POST']) {
    for (const [input,tokens] of globalCases) {
      const result = await call(method, '/_analyze', input, 200, '');
      assert.deepEqual(result.tokens, tokens);
    }
    for (const input of rejected) {
      const result = await call(method, '/_analyze', input, 400, '');
      assert.ok(result.error);
    }
  }
  console.log(port, 2 * (globalCases.length + rejected.length), 'global analysis checks passed');
  await call('PUT', '', {mappings:{properties:{title:{type:'text'},code:{type:'keyword'}}}});
  try {
    for (const method of ['GET','POST']) {
      for (const [input,tokens] of cases) {
        assert.deepEqual((await call(method, '/_analyze', input)).tokens, tokens, JSON.stringify(input));
      }
    }
    console.log(port, 2 * cases.length, 'analysis checks passed, including UTF-16 offsets');
  } finally {
    await call('DELETE', '');
  }
}
