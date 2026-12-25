// Compare index settings, single-document write forms, delete by query, added
// mapping fields and update by query on disposable loopback servers. Every
// expectation is fixed here, so the same run must pass on RustSearch and on
// the OpenSearch 3.9.0 reference.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/document-reference.mjs PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port) <= 65535);
  const root = 'http://127.0.0.1:' + port;
  const name = 'forms-' + randomUUID();
  const base = root + '/' + name;

  async function send(method, path, body, at = base) {
    const response = await fetch(at + path, {
      method, redirect: 'error', signal: AbortSignal.timeout(15000),
      headers: {'Content-Type': 'application/json'},
      body: body === undefined ? undefined : JSON.stringify(body)
    });
    return {status: response.status, data: await response.json()};
  }
  function expect(reply, status, type) {
    assert.equal(reply.status, status, JSON.stringify(reply));
    if (type) assert.equal(reply.data.error.type, type);
    return reply.data;
  }
  const source = async id => expect(await send('GET', '/_doc/' + id), 200)._source;
  const count = async query => {
    expect(await send('POST', '/_refresh'), 200);
    return expect(await send('POST', '/_count', {query}), 200).count;
  };

  expect(await send('PUT', '', {
    settings: {number_of_shards: 1, number_of_replicas: 0},
    mappings: {properties: {kind: {type: 'keyword'}, n: {type: 'long'}}}
  }), 200);
  try {
    const {settings} = expect(await send('GET', '/_settings'), 200)[name];
    const {number_of_shards, number_of_replicas, provided_name} = settings.index;
    assert.deepEqual([number_of_shards, number_of_replicas, provided_name], ['1', '0', name]);
    expect(await send('GET', '/_settings', undefined, root + '/missing-' + randomUUID()), 404, 'index_not_found_exception');
    const shardsOnly = {[name]: {settings: {index: {number_of_shards: '1'}}}};
    for (const path of ['/_settings/index.number_of_shards', '/_setting/index.number_of_shards', '/_settings/index.number_of_sh*']) {
      assert.deepEqual(expect(await send('GET', path), 200), shardsOnly, path);
    }
    assert.equal(expect(await send('GET', '/_settings/_all'), 200)[name].settings.index.provided_name, name);
    for (const path of ['/_settings/number_of_shards', '/_settings/index.absent']) assert.deepEqual(expect(await send('GET', path), 200), {}, path);
    // Another index may exist on the server, so look only at this one.
    for (const path of ['/_settings', '/_settings/index.number_of_shards']) {
      const row = expect(await send('GET', path, undefined, root), 200)[name];
      assert.equal(row.settings.index.number_of_shards, '1', path);
      assert.equal('provided_name' in row.settings.index, path === '/_settings');
    }

    // POST with an ID creates, then replaces.
    let reply = expect(await send('POST', '/_doc/a', {kind: 'odd', n: 1}), 201);
    assert.deepEqual([reply.result, reply._version, reply._id], ['created', 1, 'a']);
    reply = expect(await send('POST', '/_doc/a', {kind: 'odd', n: 2}), 200);
    assert.deepEqual([reply.result, reply._version], ['updated', 2]);
    assert.deepEqual(await source('a'), {kind: 'odd', n: 2});
    // op_type=create refuses an existing ID and keeps the stored source.
    expect(await send('POST', '/_doc/a?op_type=create', {n: 3}), 409, 'version_conflict_engine_exception');
    expect(await send('PUT', '/_doc/a?op_type=create', {n: 3}), 409, 'version_conflict_engine_exception');
    assert.deepEqual(await source('a'), {kind: 'odd', n: 2});
    reply = expect(await send('POST', '/_doc/b?op_type=create', {kind: 'even', n: 2}), 201);
    assert.equal(reply.result, 'created');
    reply = expect(await send('PUT', '/_doc/c?op_type=index', {kind: 'odd', n: 3}), 201);
    assert.equal(reply.result, 'created');
    expect(await send('PUT', '/_doc/c?op_type=delete', {n: 3}), 400);

    // Upserts on a partial update.
    reply = expect(await send('POST', '/_update/d', {doc: {kind: 'even', n: 4}, doc_as_upsert: true}), 201);
    assert.deepEqual([reply.result, reply._version], ['created', 1]);
    reply = expect(await send('POST', '/_update/d', {doc: {n: 40}, doc_as_upsert: true}), 200);
    assert.deepEqual([reply.result, reply._version], ['updated', 2]);
    assert.deepEqual(await source('d'), {kind: 'even', n: 40});
    reply = expect(await send('POST', '/_update/e', {doc: {n: 50}, upsert: {kind: 'odd', n: 5}}), 201);
    assert.equal(reply.result, 'created');
    assert.deepEqual(await source('e'), {kind: 'odd', n: 5});
    reply = expect(await send('POST', '/_update/e', {doc: {n: 50}, upsert: {kind: 'odd', n: 5}}), 200);
    assert.equal(reply.result, 'updated');
    assert.deepEqual(await source('e'), {kind: 'odd', n: 50});
    expect(await send('POST', '/_update/missing', {doc: {n: 1}}), 404, 'document_missing_exception');

    // Delete by query removes exactly the matching documents.
    const lines = [];
    for (let i = 0; i < 20; i++) {
      lines.push(JSON.stringify({index: {_id: 'k' + i}}), JSON.stringify({kind: i % 2 ? 'odd' : 'even', n: i}));
    }
    const bulk = await fetch(base + '/_bulk', {
      method: 'POST', redirect: 'error', signal: AbortSignal.timeout(15000),
      headers: {'Content-Type': 'application/x-ndjson'}, body: lines.join('\n') + '\n'
    });
    assert.equal(bulk.status, 200);
    assert.equal((await bulk.json()).errors, false);
    assert.equal(await count({term: {kind: 'odd'}}), 13);
    assert.equal(await count({match_all: {}}), 25);
    const summary = data => [data.total, data.deleted, data.batches, data.version_conflicts,
      data.noops, data.failures, data.timed_out];
    reply = expect(await send('POST', '/_delete_by_query', {query: {term: {kind: 'odd'}}}), 200);
    assert.deepEqual(summary(reply), [13, 13, 1, 0, 0, [], false]);
    assert.equal(await count({term: {kind: 'odd'}}), 0);
    assert.equal(await count({match_all: {}}), 12);
    reply = expect(await send('POST', '/_delete_by_query?max_docs=3', {query: {term: {kind: 'even'}}}), 200);
    assert.deepEqual(summary(reply), [3, 3, 1, 0, 0, [], false]);
    assert.equal(await count({term: {kind: 'even'}}), 9);
    reply = expect(await send('POST', '/_delete_by_query', {query: {term: {kind: 'none'}}}), 200);
    assert.deepEqual(summary(reply), [0, 0, 0, 0, 0, [], false]);
    reply = expect(await send('POST', '/_delete_by_query', {query: {range: {n: {gte: 16}}}}), 200);
    assert.deepEqual(summary(reply), [2, 2, 1, 0, 0, [], false]);
    assert.equal(await count({match_all: {}}), 7);
    expect(await send('POST', '/_delete_by_query', {query: {match_all: {}}},
      root + '/missing-' + randomUUID()), 404, 'index_not_found_exception');
    // Adding fields keeps documents, a repeated field is accepted, a type change is refused.
    expect(await send('PUT', '/_mapping', {properties: {stock: {type: 'long'}, title: {type: 'text'}}}), 200);
    expect(await send('POST', '/_mapping', {properties: {kind: {type: 'keyword'}}}), 200);
    expect(await send('PUT', '/_mapping', {properties: {}}), 200);
    expect(await send('PUT', '/_mapping', {properties: {kind: {type: 'long'}}}), 400, 'illegal_argument_exception');
    expect(await send('PUT', '/_mapping', {properties: {a: {type: 'long'}}}, root + '/missing-' + randomUUID()),
      404, 'index_not_found_exception');
    const fields = expect(await send('GET', '/_mapping'), 200)[name].mappings.properties;
    assert.deepEqual([fields.kind.type, fields.n.type, fields.stock.type, fields.title.type],
      ['keyword', 'long', 'long', 'text']);
    expect(await send('PUT', '/_doc/s', {kind: 'stocked', n: 1, stock: 4, title: 'blue boat'}), 201);
    assert.equal(await count({range: {stock: {gte: 4}}}), 1);
    assert.equal(await count({match: {title: 'boat'}}), 1);
    assert.deepEqual(await source('s'), {kind: 'stocked', n: 1, stock: 4, title: 'blue boat'});
    // Update by query: an increment, a plain rewrite, max_docs and the reply shape.
    expect(await send('PUT', '/_doc/u1?refresh=true', {kind: 'upd', n: 1}), 201);
    expect(await send('PUT', '/_doc/u2?refresh=true', {kind: 'upd', n: 2}), 201);
    const versions = async () => Promise.all(['u1', 'u2'].map(async id => expect(await send('GET', '/_doc/' + id), 200)._version));
    const [v1, v2] = await versions();
    const increment = {source: 'ctx._source.n += params.delta', lang: 'painless', params: {delta: 10}};
    const updated = expect(await send('POST', '/_update_by_query?refresh=true', {query: {term: {kind: 'upd'}}, script: increment}), 200);
    assert.deepEqual(Object.keys(updated).sort(), ['batches', 'deleted', 'failures', 'noops', 'requests_per_second', 'retries',
      'throttled_millis', 'throttled_until_millis', 'timed_out', 'took', 'total', 'updated', 'version_conflicts']);
    assert.deepEqual([updated.total, updated.updated, updated.deleted, updated.batches, updated.version_conflicts, updated.noops, updated.failures],
      [2, 2, 0, 1, 0, 0, []]);
    assert.deepEqual([await source('u1'), await source('u2')], [{kind: 'upd', n: 11}, {kind: 'upd', n: 12}]);
    assert.deepEqual(await versions(), [v1 + 1, v2 + 1]);
    const plain = expect(await send('POST', '/_update_by_query?refresh=true', {query: {term: {kind: 'upd'}}}), 200);
    assert.deepEqual([plain.total, plain.updated], [2, 2]);
    assert.deepEqual(await source('u1'), {kind: 'upd', n: 11});
    assert.deepEqual(await versions(), [v1 + 2, v2 + 2]);
    const capped = expect(await send('POST', '/_update_by_query?refresh=true', {query: {term: {kind: 'upd'}}, max_docs: 1, script: increment}), 200);
    assert.deepEqual([capped.total, capped.updated], [1, 1]);
    assert.equal(await count({range: {n: {gte: 21}}}), 1);
    expect(await send('POST', '', {query: {term: {kind: 'upd'}}}, root + '/missing-' + randomUUID() + '/_update_by_query'), 404, 'index_not_found_exception');
    console.log(port, 'settings, POST with an ID, op_type, upserts, delete by query, added fields and update by query passed');
  } finally {
    expect(await send('DELETE', ''), 200);
  }
}
