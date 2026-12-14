// Run only against disposable loopback servers. Native k-NN and an exhaustive
// OpenSearch script over scalar columns are separate tests. The latter is not ANN.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
const requireKnn = ports[0] === '--require-knn';
if (requireKnn) ports.shift();
assert.ok(ports.length, 'Usage: node benchmarks/vectors.mjs [--require-knn] PORT [PORT ...]');
for (const port of ports) assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);

const dimension = 6;
const k = 5;
let seed = 1401;
// Dyadic fractions make both coordinates and squared differences exact.
function vector() {
  return Array.from({length: dimension}, () => {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    return ((seed >>> 22) - 512) / 512;
  });
}
const rows = Array.from({length: 64}, (_, i) => ({
  id: String(i), group: i < 3 ? 'rare' : i % 2 ? 'east' : 'west', point: vector()
}));
const queries = [rows[0].point, rows[21].point, ...Array.from({length: 6}, vector)];

function exact(q, group) {
  const ranked = rows.filter(row => !group || row.group === group).map(({id, point}) => ({
    id, distance: point.reduce((sum, x, i) => sum + (x - q[i]) ** 2, 0)
  })).sort((a, b) => a.distance - b.distance);
  for (let i = 1; i < Math.min(ranked.length, k + 1); i++) {
    assert.ok(ranked[i - 1].distance < ranked[i].distance, 'Ambiguous fixture');
  }
  return ranked.slice(0, k);
}

function knn(vector, filter) {
  return {knn: {point: {vector, k, ...(filter && {filter})}}};
}

function exhaustive(q, filter) {
  // A multi-valued numeric field sorts doc values, losing coordinate order.
  const source = `double sum = 0;
    for (int i = 0; i < params.q.size(); i++) {
      double delta = doc['v' + i].value - params.q[i];
      sum += delta * delta;
    }
    return 1.0 / (1.0 + sum);`;
  return {script_score: {query: filter ?? {match_all: {}}, script: {lang: 'painless', source, params: {q}}}};
}

async function probe(port) {
  async function send(method, path, body, statuses = [200]) {
    const lines = typeof body === 'string';
    const response = await fetch('http://127.0.0.1:' + port + path, {
      method, redirect: 'error', signal: AbortSignal.timeout(15000),
      headers: {'content-type': lines ? 'application/x-ndjson' : 'application/json'},
      body: lines ? body : JSON.stringify(body)
    });
    const data = await response.json();
    assert.ok(statuses.includes(response.status), method + ' ' + path + ' returned ' + response.status);
    if (response.status === 400) assert.ok(data.error?.type && data.error.reason);
    return {status: response.status, data};
  }
  const {data: info} = await send('GET', '/');
  const os = info.version.distribution === 'opensearch';
  assert.ok(os || info.name === 'RustSearch');
  console.log(port, os ? 'OpenSearch' : 'RustSearch', info.version.number);
  const own = [];
  try {
    const native = '/knn-' + randomUUID();
    const group = {type: 'keyword'};
    const point = {type: 'knn_vector', dimension};
    if (os) point.method = {name: 'hnsw', engine: 'lucene', space_type: 'l2'};
    const mapping = await send('PUT', native, {
      ...(os && {settings: {'index.knn': true, number_of_shards: 1, number_of_replicas: 0}}),
      mappings: {properties: {group, point}}
    }, [200, 400]);
    const supported = mapping.status === 200;
    if (supported) own.push(native);
    else {
      console.log(port, 'Native index rejected (400)', mapping.data.error.type);
      if (os) {
        const bare = '/bare-' + randomUUID();
        const result = await send('PUT', bare, {
          mappings: {properties: {point: {type: 'knn_vector', dimension}}}
        }, [200, 400]);
        if (result.status === 200) own.push(bare);
        assert.equal(result.status, 400, 'Mapping accepted without settings, review native configuration');
        console.log(port, 'Bare knn_vector mapping rejected (400)', result.data.error.type);
      }
    }

    const scalar = '/scalar-' + randomUUID();
    const fields = queries[0].map((_, i) => 'v' + i);
    const properties = Object.fromEntries(fields.map(field => [field, {type: 'double'}]));
    await send('PUT', scalar, {mappings: {properties: {group, ...properties}}});
    own.push(scalar);
    for (const index of own) {
      const isNative = index === native;
      const lines = rows.flatMap(({id, point, group}) => [
        {index: {_id: id}}, isNative ? {group, point} :
          {group, ...Object.fromEntries(fields.map((field, i) => [field, point[i]]))}
      ]).map(value => JSON.stringify(value)).join('\n') + '\n';
      const {data} = await send('POST', index + '/_bulk?refresh=true', lines);
      assert.equal(data.errors, false);
      assert.equal(data.items.length, rows.length);
      const search = (query, statuses) => send('POST', index + '/_search', {size: k, query}, statuses);
      if (!isNative && !supported) {
        await search(knn(queries[0]), [400]);
        console.log(port, 'Native query rejected (400), native recall unavailable');
      }
      if (!isNative && !os) {
        await search(exhaustive(queries[0]), [400]);
        console.log(port, 'Scalar script_score rejected (400)');
        continue;
      }
      const mode = isNative ? 'native' : 'scalar-script';
      for (const group of [null, 'east', 'west', 'rare', 'absent']) {
        const filter = group ? {term: {group}} : undefined;
        let found = 0, expected = 0, inOrder = 0;
        for (const q of queries) {
          const truth = exact(q, group);
          const {data} = await search(isNative ? knn(q, filter) : exhaustive(q, filter));
          assert.equal(data._shards.failed, 0);
          const hits = data.hits.hits;
          const ids = hits.map(hit => hit._id);
          assert.equal(new Set(ids).size, ids.length);
          assert.equal(ids.length, truth.length);
          for (const hit of hits) {
            assert.equal(hit._index, index.slice(1));
            const row = rows.find(row => row.id === hit._id);
            assert.ok(row && (!group || row.group === group), 'Out-of-scope hit');
          }
          found += truth.filter(row => ids.includes(row.id)).length;
          expected += truth.length;
          if (truth.every((row, i) => row.id === ids[i])) inOrder++;
        }
        console.log(JSON.stringify({port, mode, group, queries: queries.length, k, inOrder,
          found, expected, recall: expected ? found / expected : null}));
        assert.equal(inOrder, queries.length, 'Top-k differs from exhaustive squared L2');
      }
    }
    return supported;
  } finally {
    const cleanup = await Promise.allSettled(own.map(index => send('DELETE', index)));
    assert.ok(cleanup.every(row => row.status === 'fulfilled'), 'Test index cleanup failed');
  }
}

const supported = [];
for (const port of ports) supported.push(await probe(port));
if (requireKnn) assert.ok(supported.every(Boolean), 'Native k-NN required on every target');
