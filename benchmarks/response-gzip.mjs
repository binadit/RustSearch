// Use disposable loopback instances only. node:http preserves content encoding
// so we can inspect the bytes before decompression, excluding HTTP framing.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {request} from 'node:http';
import {isDeepStrictEqual} from 'node:util';
import {gunzipSync} from 'node:zlib';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/response-gzip.mjs PORT [SECOND_PORT]');
for (const port of ports) assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);

const maxBytes = 1024 * 1024;
const source = {
  code: '0042',
  text: Array.from({length: 2048}, (_, i) =>
    'Inspection ' + i + ': café printer connected, status OK, unit ' + (i % 37) + '.'
  ).join('\n')
};

function send(port, method, path, body, accept, expected = 200) {
  const headers = {};
  const data = body === undefined ? undefined : JSON.stringify(body);
  if (data !== undefined) {
    headers['content-type'] = 'application/json';
    headers['content-length'] = Buffer.byteLength(data);
  }
  if (accept !== undefined) headers['accept-encoding'] = accept;
  return new Promise((resolve, reject) => {
    const req = request({
      host: '127.0.0.1', port: Number(port), method, path, headers,
      agent: false, signal: AbortSignal.timeout(15000)
    }, async response => {
      try {
        const chunks = [];
        let size = 0;
        for await (const chunk of response) {
          size += chunk.length;
          assert.ok(size <= maxBytes, 'Unexpectedly large response');
          chunks.push(chunk);
        }
        assert.equal(response.statusCode, expected, method + ' ' + path + ' returned ' + response.statusCode);
        if ('content-length' in response.headers) {
          assert.equal(Number(response.headers['content-length']), size, 'Encoded Content-Length');
        }
        resolve({headers: response.headers, wire: Buffer.concat(chunks, size)});
      } catch (error) {
        reject(error);
      }
    });
    req.on('error', reject);
    req.end(data);
  });
}

async function probe(port) {
  const index = 'response-gzip-' + randomUUID();
  const path = '/' + index;
  const mappings = {properties: {code: {type: 'keyword'}, text: {type: 'text'}}};
  await send(port, 'PUT', path, {mappings});
  try {
    await send(port, 'PUT', path + '/_doc/1?refresh=true', source, undefined, 201);
    const cases = [
      ['GET', '/_doc/1', undefined],
      ['POST', '/_search', {query: {term: {code: '0042'}}}]
    ];
    const gaps = [];
    for (const [method, route, body] of cases) {
      for (const accept of [undefined, 'identity', 'gzip']) {
        const {headers, wire} = await send(port, method, path + route, body, accept);
        const encoding = headers['content-encoding']?.toLowerCase() ?? 'identity';
        assert.ok(['identity', 'gzip'].includes(encoding), 'Unexpected Content-Encoding');
        assert.match(headers['content-type'], /^application\/json(?:;|$)/i);
        if (encoding !== (accept ?? 'identity')) gaps.push({method, route, accept, encoding});
        const decoded = encoding === 'gzip' ? gunzipSync(wire, {maxOutputLength: maxBytes}) : wire;
        assert.ok(decoded.length > 100_000, 'Expected a large JSON response');
        if (encoding === 'gzip') assert.ok(wire.length < decoded.length, 'Expected a smaller gzip payload');
        const result = JSON.parse(new TextDecoder('utf-8', {fatal: true}).decode(decoded));
        if (method === 'POST') {
          assert.equal(result.hits.total.value, 1);
          assert.equal(result.hits.hits.length, 1);
        }
        const doc = method === 'POST' ? result.hits.hits[0] : result;
        assert.equal(doc._index, index);
        assert.equal(doc._id, '1');
        assert.ok(isDeepStrictEqual(doc._source, source), 'Source changed during transport');
        console.log(JSON.stringify({port, method, route, accept: accept ?? null, encoding,
          encodedBytes: wire.length, decodedBytes: decoded.length}));
      }
    }
    assert.deepEqual(gaps, [], 'Response content negotiation mismatches');
  } finally {
    await send(port, 'DELETE', path);
  }
}

for (const port of ports) await probe(port);
