// Compare index settings, single-document write forms, delete by query and added
// mapping fields on disposable loopback servers. Every expectation is fixed
// here, so the same run must
// pass on RustSearch and on the OpenSearch 3.9.0 reference.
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
    console.log(port, 'settings, POST with an ID, op_type, upserts, delete by query and added fields passed');
  } finally {
    expect(await send('DELETE', ''), 200);
  }
}
