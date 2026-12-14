// Usage from rustsearch/: cargo build --release --locked -p rustsearch-server
// node benchmarks/load.mjs [concurrency=10] [requests=1000] [binary=target/release/rustsearch]
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';

const concurrency = Number(process.argv[2] ?? 10);
const requests = Number(process.argv[3] ?? 1000);
const binary = process.argv[4] ?? 'target/release/rustsearch';
assert.ok(Number.isInteger(concurrency) && concurrency >= 1 && concurrency <= 150);
assert.ok(Number.isSafeInteger(requests) && requests >= concurrency && requests <= 100000);
const variants = 100000;
const wide = process.env.RUSTSEARCH_WIDE === '1';
const topK = Number(process.env.RUSTSEARCH_TOP_K ?? 0);
assert.ok([0,1,3,10].includes(topK) && !(topK && wide));
const warmup = wide ? 2 : topK ? 20 : 100;
const data = await mkdtemp(join(tmpdir(), 'rustsearch-load-'));
const server = spawn(binary, ['--data', data, '--bind', '127.0.0.1:0'], {
  stdio: ['ignore', 'pipe', 'inherit']
});
const closed = new Promise(resolve => server.once('close', resolve));
let base;

async function request(path, body, method = 'POST') {
  const bulk = typeof body === 'string';
  const response = await fetch(base + path, {
    method,
    body: bulk ? body : JSON.stringify(body),
    headers: {'content-type': bulk ? 'application/x-ndjson' : 'application/json'},
    signal: AbortSignal.timeout(bulk ? 120000 : 15000)
  });
  const result = await response.json();
  if (!response.ok) throw new Error('HTTP ' + response.status);
  return result;
}

function ean(id) {
  const digits = String(id + 100).padStart(12, '0');
  const sum = [...digits].reduce((n, d, i) => n + Number(d) * (i % 2 ? 3 : 1), 0);
  return digits + (10 - sum % 10) % 10;
}

async function populate() {
  const properties = Object.fromEntries(Object.entries({
    name: 'text', ean: 'keyword', size: 'long', color: 'keyword', price: 'long'
  }).map(([field,type]) => [field, {type}]));
  await request('', {mappings:{properties}}, 'PUT');
  for (let start = 0; start < variants; start += 5000) {
    const lines = [];
    for (let id = start; id < start + 5000; id++) {
      const row = {
        name: 'werkschoen serie' + Math.floor(id / 100),
        ean: ean(id),
        size: 38 + id % 10,
        color: 'color' + Math.floor(id / 10) % 10,
        price: 6000 + (id % 100) * 100
      };
      lines.push(JSON.stringify({index:{_id:String(id)}}), JSON.stringify(row));
    }
    const result = await request('/_bulk', lines.join('\n') + '\n');
    assert.equal(result.errors, false);
    assert.equal(result.items.length, 5000);
  }
  assert.equal((await request('/_count', {query:{match_all:{}}})).count, variants);
}

// Each series has exactly 100 variants. Verify every response, including empty/missing buckets.
async function search(i) {
  if (topK) {
    // All products share one term. Exactly 100 variants also match the rare
    // series term, which must put them ahead of every single-term match.
    const series = 'serie' + (i * 7919) % 1000;
    const result = await request('/_search',{
      query:{match:{name:{query:'werkschoen '+series,operator:'or'}}},size:topK
    });
    assert.equal(result.hits.total.value,variants);
    const hits = result.hits.hits;
    assert.equal(hits.length,topK);
    assert.equal(new Set(hits.map(hit=>hit._id)).size,topK);
    for (const hit of hits) {
      assert.equal(hit._source.name,'werkschoen '+series);
      assert.ok(Number.isFinite(hit._score) && hit._score>0);
    }
    return;
  }
  if (wide) {
    const result = await request('/_search',{size:0,aggs:{
      colors:{terms:{field:'color'},aggs:{codes:{cardinality:{field:'ean'}}}}
    }});
    assert.equal(result.hits.total.value,variants);
    const buckets = result.aggregations.colors.buckets;
    assert.deepEqual(buckets.map(b => b.key).sort(), Array.from({length:10},(_,i) => 'color'+i));
    for (const bucket of buckets) {
      assert.equal(bucket.doc_count,variants / 10);
      assert.equal(bucket.codes.value,variants / 10);
    }
    return;
  }
  const id = (i * 7919) % variants;
  const match = {match:{name:'serie' + Math.floor(id / 100)}};
  switch (i % 5) {
    case 0:
    case 1: {
      const result = await request('/_search', {query:{term:{ean:ean(id)}}});
      assert.equal(result.hits.total.value, 1);
      assert.equal(result.hits.hits[0]._id, String(id));
      return;
    }
    case 2: {
      const result = await request('/_search', {query:match});
      assert.equal(result.hits.total.value, 100);
      assert.equal(result.hits.hits.length, 10);
      return;
    }
    case 3: {
      const size = 38 + id % 10;
      const filter = [{range:{price:{lt:11000}}}, {term:{size}}];
      const result = await request('/_search', {query:{bool:{must:match,filter}},sort:[{price:'asc'}]});
      assert.equal(result.hits.total.value, 5);
      assert.deepEqual(result.hits.hits.map(hit => hit._source.price),
        Array.from({length:5}, (_,j) => 6000 + j * 1000 + (size - 38) * 100));
      return;
    }
    default: {
      const result = await request('/_search', {query:match,size:0,aggs:{colors:{terms:{field:'color'}}}});
      const buckets = result.aggregations.colors.buckets;
      assert.equal(buckets.length, 10);
      assert.ok(buckets.every(bucket => bucket.doc_count === 10));
    }
  }
}

async function run(count, offset) {
  const latencies = [];
  const failures = {};
  let next = 0;
  const start = performance.now();
  await Promise.all(Array.from({length:concurrency}, async () => {
    while (next < count) {
      const i = next++;
      const before = performance.now();
      try {
        await search(offset + i);
        latencies.push(performance.now() - before);
      } catch (error) {
        const cause = error.code === 'ERR_ASSERTION' ? 'wrong result' : error.message;
        failures[cause] = (failures[cause] ?? 0) + 1;
      }
    }
  }));
  const seconds = (performance.now() - start) / 1000;
  latencies.sort((a,b) => a - b);
  const percentile = p => latencies.length ? +latencies[Math.ceil(p * latencies.length) - 1].toFixed(2) : null;
  return {
    successes:latencies.length, failures,
    errorPercent:+((count - latencies.length) * 100 / count).toFixed(3),
    successfulRequestsPerSecond:+(latencies.length / seconds).toFixed(2),
    successLatencyMs:{p50:percentile(0.5),p95:percentile(0.95),p99:percentile(0.99)}
  };
}

try {
  const lines = createInterface({input:server.stdout});
  const [message] = await Promise.race([
    once(lines, 'line', {signal:AbortSignal.timeout(15000)}),
    once(server, 'error').then(([error]) => {throw error;})
  ]);
  assert.match(message, /^RustSearch listening on http:\/\/127\.0\.0\.1:\d+$/);
  base = message.split(' ').at(-1) + '/load';
  const start = performance.now();
  await populate();
  const importSeconds = +((performance.now() - start) / 1000).toFixed(2);
  const warm = await run(warmup, 0);
  const measured = await run(requests, warmup);
  console.log(JSON.stringify({binary,wide,topK,variants,importSeconds,concurrency,warmup,
    warmupFailures:warm.failures,requests,...measured}, null, 2));
  if (measured.successes !== requests || warm.successes !== warmup) process.exitCode = 1;
} finally {
  server.kill('SIGINT');
  const cleanup = setTimeout(() => server.kill('SIGKILL'), 10000);
  await closed;
  clearTimeout(cleanup);
  await rm(data, {recursive:true,force:true});
}
