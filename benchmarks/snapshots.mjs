// Only use disposable loopback servers that allow file system repositories:
// RustSearch with --backup-root, OpenSearch with path.repo.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/snapshots.mjs PORT [PORT ...]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(+port <= 65535);
  const prefix = 'snap-' + randomUUID() + '-', owned = [];
  async function call(method, path, status = 200, body) {
    const response = await fetch('http://127.0.0.1:' + port + path, {method, redirect: 'error', signal: AbortSignal.timeout(60000),
      headers: {'content-type': 'application/json'}, body: body && JSON.stringify(body)});
    const text = await response.text();
    assert.equal(response.status, status, `${method} ${path} returned ${response.status} ${text.slice(0, 300)}`);
    return text ? JSON.parse(text) : null;
  }
  const failure = async (method, path, status, type, body) => assert.equal((await call(method, path, status, body)).error.type, type, `${method} ${path}`);
  const repo = '/_snapshot/' + prefix + 'repo', items = prefix + 'items', other = prefix + 'other';
  const settings = {type: 'fs', settings: {location: prefix + 'files'}};
  const wait = '?wait_for_completion=true';
  try {
    await failure('GET', repo, 404, 'repository_missing_exception');
    await failure('DELETE', repo, 404, 'repository_missing_exception');
    await failure('PUT', repo + '/none', 404, 'repository_missing_exception');
    assert.deepEqual(await call('PUT', repo, 200, settings), {acknowledged: true});
    owned.push(repo);
    assert.deepEqual(await call('GET', repo), {[prefix + 'repo']: settings});
    assert.deepEqual((await call('GET', '/_snapshot'))[prefix + 'repo'], settings);
    assert.equal(Object.keys((await call('POST', repo + '/_verify')).nodes).length, 1);
    assert.deepEqual(await call('GET', repo + '/_all'), {snapshots: []});
    for (const [method, path] of [['GET', '/one'], ['DELETE', '/one'], ['GET', '/one/_status']]) await failure(method, repo + path, 404, 'snapshot_missing_exception');

    for (const name of [items, other]) {
      owned.push('/' + name);
      await call('PUT', '/' + name, 200, {mappings: {properties: {code: {type: 'keyword'}, stock: {type: 'long'}}}});
      for (const id of ['1', '2', '3']) await call('PUT', `/${name}/_doc/${id}?refresh=true`, 201, {code: 'A' + id, stock: +id});
    }
    await call('PUT', `/${items}/_doc/1?refresh=true`, 200, {code: 'A1', stock: 10});
    await call('DELETE', `/${items}/_doc/3?refresh=true`);
    const before = await call('GET', `/${items}/_doc/1`);
    const indices = `${items},${other}`;
    const {snapshot} = await call('PUT', `${repo}/one${wait}`, 200, {indices, include_global_state: false});
    assert.deepEqual([snapshot.snapshot, snapshot.state, [...snapshot.indices].sort(), snapshot.failures, snapshot.shards],
      ['one', 'SUCCESS', [items, other], [], {total: 2, failed: 0, successful: 2}]);
    assert.match(snapshot.start_time, /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$/);
    assert.equal(Date.parse(snapshot.end_time), snapshot.end_time_in_millis);
    await failure('PUT', `${repo}/one`, 400, 'invalid_snapshot_name_exception', {indices});
    await failure('PUT', `${repo}/Upper`, 400, 'invalid_snapshot_name_exception', {indices});
    await failure('PUT', `${repo}/lost${wait}`, 404, 'index_not_found_exception', {indices: prefix + 'none'});

    // Unchanged segments are not stored twice.
    const {snapshots: [first]} = await call('GET', `${repo}/one/_status`);
    assert.equal(first.shards_stats.done, 2);
    // RustSearch also stores equal files of two indexes once.
    assert.ok(first.stats.incremental.size_in_bytes > 0 && first.stats.incremental.size_in_bytes <= first.stats.total.size_in_bytes);
    await call('PUT', `${repo}/two${wait}`, 200, {indices, include_global_state: false});
    const {snapshots: [second]} = await call('GET', `${repo}/two/_status`);
    assert.equal(second.stats.incremental.file_count, 0);
    assert.equal(second.stats.total.size_in_bytes, first.stats.total.size_in_bytes);

    await call('PUT', `/${items}/_doc/9?refresh=true`, 201, {code: 'later', stock: 1});
    // Neither replaces an open index. The status may differ, so take the type.
    const refusal = await fetch(`http://127.0.0.1:${port}${repo}/one/_restore${wait}`, {method: 'POST', headers: {'content-type': 'application/json'}, body: JSON.stringify({indices: items})});
    assert.equal((await refusal.json()).error.type, 'snapshot_restore_exception');
    assert.ok(refusal.status >= 400);
    await failure('POST', `${repo}/one/_restore${wait}`, 404, 'index_not_found_exception', {indices: prefix + 'none'});
    const rename = {indices: items, include_global_state: false, include_aliases: false, rename_pattern: 'snap-(.+)', rename_replacement: 'snap-$1-back'};
    owned.push(`/${items}-back`);
    const restored = await call('POST', `${repo}/one/_restore${wait}`, 200, rename);
    assert.deepEqual(restored.snapshot, {snapshot: 'one', indices: [items + '-back'], shards: {total: 1, failed: 0, successful: 1}});
    assert.deepEqual(await call('GET', `/${items}-back/_doc/1`), {...before, _index: items + '-back'});
    const found = await call('POST', `/${items}-back/_search`, 200, {query: {match_all: {}}, sort: [{stock: 'asc'}]});
    assert.deepEqual(found.hits.hits.map(hit => [hit._id, hit._source.stock]), [['2', 2], ['1', 10]]);

    // A copy with fewer indexes, then clean up in any order.
    assert.deepEqual(await call('PUT', `${repo}/one/_clone/part`, 200, {indices: other}), {acknowledged: true});
    await call('DELETE', repo + '/one');
    await failure('GET', repo + '/one', 404, 'snapshot_missing_exception');
    const listed = (await call('GET', repo + '/_all')).snapshots;
    assert.deepEqual(listed.map(row => [row.snapshot, [...row.indices].sort()]), [['two', [items, other]], ['part', [other]]]);
    owned.push(`/${other}-back`);
    await call('POST', `${repo}/part/_restore${wait}`, 200, {...rename, indices: other});
    assert.equal((await call('GET', `/${other}-back/_count`)).count, 3);
    for (const name of ['two', 'part']) await call('DELETE', `${repo}/${name}`);
    assert.deepEqual(Object.keys((await call('POST', repo + '/_cleanup')).results).sort(), ['deleted_blobs', 'deleted_bytes']);
    console.log(`snapshots passed on ${port}`);
  } finally {
    for (const path of owned.reverse()) await fetch('http://127.0.0.1:' + port + path, {method: 'DELETE', signal: AbortSignal.timeout(30000)});
  }
}
