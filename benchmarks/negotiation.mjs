// Use NODE_PATH with an external install of @opensearch-project/opensearch@3.10.0.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {createRequire} from 'node:module';

const require = createRequire(import.meta.url);
const {Client} = require('@opensearch-project/opensearch');
const version = require('@opensearch-project/opensearch/package.json').version;
const json = 'application/json';
const vendor = 'application/vnd.opensearch+json';
const compat = v => vendor + '; compatible-with=' + v;
const args = process.argv.slice(2);
const strict = args[0] === '--strict';
if (strict) args.shift();
assert.ok(args.length === 1 || args.length === 2, 'Usage: node benchmarks/negotiation.mjs [--strict] PORT [SECOND_PORT]');
for (const port of args) assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);

async function probe(port) {
  const client = new Client({node:'http://127.0.0.1:' + port, maxRetries:0, requestTimeout:10000});
  const index = 'negotiation-' + randomUUID();
  let wire;
  client.on('request', (err, event) => {
    if (!err) {
      const {method, path, headers} = event.meta.request.params;
      wire = {method, path, accept:headers.accept, type:headers['content-type']};
    }
  });
  const gaps = [];
  try {
    const info = await client.info();
    assert.deepEqual(wire, {method:'GET', path:'/', accept:undefined, type:undefined});
    const number = info.body.version.number;
    assert.equal(typeof number, 'string');
    assert.ok(number.length);
    const rust = info.body.name === 'RustSearch';
    if (!rust) assert.equal(info.body.version.distribution, 'opensearch');
    console.log(JSON.stringify({port, client:version, engine:rust ? 'RustSearch' : 'OpenSearch', number}));
    await client.indices.create({index, body:{mappings:{properties:{amount:{type:'long'}}}}});
    try {
      await client.index({index, id:'one', refresh:true, body:{amount:42}});
      async function search(accept, type, expected = 200) {
        const headers = {};
        if (accept) headers.accept = accept;
        if (type) headers['content-type'] = type;
        let result;
        try {
          result = await client.search({index, body:{query:{term:{amount:42}}}}, {headers});
        } catch (error) {
          if (error.meta?.statusCode !== 406) throw error;
          result = error.meta;
        }
        assert.deepEqual(wire, {method:'POST', path:'/' + index + '/_search', accept, type:type ?? json});
        const {statusCode:status, body} = result;
        const response = result.headers['content-type'];
        assert.match(response, /^application\/json(?:;|$)/i);
        if (status === 200) {
          assert.deepEqual(body.hits.hits.map(hit => hit._id), ['one']);
          assert.equal(body.hits.total.value, 1);
        } else {
          assert.equal(body.status, 406);
          assert.ok(body.error);
        }
        console.log(JSON.stringify({port, accept:accept ?? null, type:wire.type, response, status, expected}));
        if (rust && status === 200 && expected === 406) gaps.push(type);
        else assert.equal(status, expected);
      }
      await search();
      for (const accept of [json, vendor, ...[2,3,999,'bogus'].map(compat), json + '; compatible-with=999']) {
        const root = await client.info({}, {headers:{accept}});
        assert.equal(root.body.version.number, number);
        assert.equal(wire.accept, accept);
        assert.match(root.headers['content-type'], /^application\/json(?:;|$)/i);
        await search(accept, accept);
      }
      await search(compat(2), compat(3));
      for (const type of ['text/plain','application/vnd.unknown+json','application/vnd.elasticsearch+json; compatible-with=7']) {
        await search(type, json);
        await search(json, type, 406);
      }
    } finally {
      await client.indices.delete({index});
    }
  } finally {
    await client.close();
  }
  console.log(JSON.stringify({port, acceptedUnsupportedTypes:gaps}));
  if (strict && gaps.length) process.exitCode = 1;
}

for (const port of args) await probe(port);
