// node benchmarks/msearch.mjs PORT [SECOND_PORT]
// Disposable loopback targets only. node:http supports GET requests with a body.
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { request } from 'node:http';

const ports = process.argv.slice(2);
assert.ok(ports.length === 1 || ports.length === 2, 'Pass one or two local HTTP ports');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port) <= 65535, 'Invalid port');
}

const expected = [
  {status:200, total:1, ids:['0']},
  {status:400},
  {status:200, total:3, ids:[], stats:{count:3, min:1, max:3, avg:2, sum:6}},
  {status:200, total:2, ids:['2','1']}
];

async function run(port) {
  const name = 'rs-msearch-' + randomUUID();
  function send(method, path, status, data = '') {
    const body = typeof data === 'string' ? data : JSON.stringify(data);
    return new Promise((resolve, reject) => {
      const req = request({
        host:'127.0.0.1', port:Number(port), method, path:'/' + name + path,
        agent:false, signal:AbortSignal.timeout(15000),
        headers:{
          'content-type':path === '/_msearch' ? 'application/x-ndjson' : 'application/json',
          'content-length':Buffer.byteLength(body)
        }
      }, async response => {
        try {
          let text = '';
          response.setEncoding('utf8');
          for await (const chunk of response) {
            text += chunk;
            assert.ok(text.length <= 1_048_576, 'Unexpectedly large response');
          }
          assert.equal(response.statusCode, status, method + ' ' + path + ': ' + text.slice(0, 256));
          resolve(JSON.parse(text));
        } catch (error) {
          reject(error);
        }
      });
      req.on('error', reject);
      req.end(body);
    });
  }

  // Never delete an index if its creation failed.
  await send('PUT', '', 200, {mappings:{properties:{amount:{type:'long'}, team:{type:'keyword'}}}});
  try {
    for (const [id, team] of ['finance','support','sales'].entries()) {
      await send('PUT', '/_doc/' + id + '?refresh=true', 201, {team, amount:id + 1});
    }
    const body = [
      {}, {query:{term:{team:'finance'}}},
      {index:name}, {sort:[{absent:'asc'}]},
      {}, {aggs:{stats:{stats:{field:'amount'}}}, size:0},
      {}, {query:{range:{amount:{gte:2}}}, sort:[{amount:'desc'}]}
    ].map(line => JSON.stringify(line) + '\n').join('');
    for (const method of ['GET','POST']) {
      const batch = await send(method, '/_msearch', 200, body);
      assert.ok(Number.isFinite(batch.took) && batch.took >= 0);
      const actual = batch.responses.map(({status, hits, error, aggregations}) => {
        if (error) {
          assert.ok(error.type && error.reason);
          return {status};
        }
        const item = {status, total:hits.total.value, ids:hits.hits.map(hit => hit._id)};
        if (aggregations) item.stats = aggregations.stats;
        return item;
      });
      assert.deepEqual(actual, expected, method + ' response order, statuses, totals, IDs and stats');
    }
    for (const malformed of ['{}\n{}', '{}\n{"query":{"unsupported":{}}}\n']) {
      assert.ok((await send('POST', '/_msearch', 400, malformed)).error);
    }
  } finally {
    await send('DELETE', '', 200);
  }
  console.log(port, '10 multi-search checks passed (4 GET, 4 POST, 2 malformed requests)');
}

for (const port of ports) await run(port);
