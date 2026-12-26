// Work without a waiting client, the list of running requests, and tables
// about recovery and snapshots. Only use disposable loopback servers:
// RustSearch with --backup-root, OpenSearch with path.repo.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/tasks.mjs PORT [PORT ...]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(+port <= 65535);
  const prefix = 'task-' + randomUUID() + '-', owned = [];
  async function call(method, path, status = 200, body) {
    const response = await fetch('http://127.0.0.1:' + port + path, {method, redirect: 'error', signal: AbortSignal.timeout(60000),
      headers: {'content-type': body === undefined || typeof body === 'object' ? 'application/json' : 'application/x-ndjson'},
      body: typeof body === 'object' ? JSON.stringify(body) : body});
    const text = await response.text();
    assert.equal(response.status, status, `${method} ${path} returned ${response.status} ${text.slice(0, 300)}`);
    return text ? JSON.parse(text) : null;
  }
  const failure = async (method, path, status, type, body) => assert.equal((await call(method, path, status, body)).error.type, type, `${method} ${path}`);
  const items = prefix + 'items', copy = prefix + 'copy';
  async function detached(path, body) {
    const started = await call('POST', path, 200, body);
    assert.deepEqual(Object.keys(started), ['task']);
    assert.match(started.task, /^[\w-]+:\d+$/);
    for (let round = 0; round < 600; round++) {
      const task = await call('GET', '/_tasks/' + started.task);
      if (task.completed) {
        assert.equal(started.task, task.task.node + ':' + task.task.id);
        return task;
      }
      await new Promise(done => setTimeout(done, 50));
    }
    assert.fail(path + ' did not finish');
  }
  try {
    owned.push('/' + items);
    await call('PUT', '/' + items, 200, {settings: {number_of_shards: 1, number_of_replicas: 0}, mappings: {properties: {stock: {type: 'long'}}}});
    const lines = Array.from({length: 30}, (_, n) => `{"index":{"_id":"${n}"}}\n{"stock":${n}}\n`).join('');
    assert.equal((await call('POST', `/${items}/_bulk?refresh=true`, 200, lines)).errors, false);

    // The destination has the same mapping and no replicas on either server.
    owned.push('/' + copy);
    const reindex = {source: {index: items}, dest: {index: copy}};
    const copied = await detached('/_reindex?wait_for_completion=false&refresh=true', reindex);
    assert.equal(copied.task.action, 'indices:data/write/reindex');
    assert.equal(copied.task.type, 'transport');
    assert.equal(copied.task.cancellable, true);
    assert.ok(copied.task.running_time_in_nanos > 0 && Math.abs(copied.task.start_time_in_millis - Date.now()) < 600000);
    assert.deepEqual([copied.response.total, copied.response.created, copied.response.failures], [30, 30, []]);
    const query = {query: {range: {stock: {lt: 12}}}};
    const updated = await detached(`/${copy}/_update_by_query?refresh=true&wait_for_completion=false`, query);
    assert.deepEqual([updated.task.action, updated.response.updated], ['indices:data/write/update/byquery', 12]);
    const deleted = await detached(`/${copy}/_delete_by_query?wait_for_completion=false&refresh=true&scroll_size=5`, query);
    assert.deepEqual([deleted.task.action, deleted.response.deleted, deleted.response.batches], ['indices:data/write/delete/byquery', 12, 3]);
    assert.equal((await call('GET', `/${copy}/_count`)).count, 18);
    // Nothing of it is still running, so there is nothing to stop either.
    const ours = Object.values((await call('GET', '/_tasks?actions=*byquery,*reindex&detailed=true')).nodes).flatMap(node => Object.values(node.tasks));
    assert.deepEqual(ours, []);
    assert.deepEqual((await call('POST', '/_tasks/_cancel?actions=*reindex')).nodes, {});
    await failure('GET', `/_tasks/${copied.task.node}:1`, 404, 'resource_not_found_exception');
    await failure('GET', '/_tasks/nonsense', 400, 'illegal_argument_exception');
    assert.ok(Array.isArray((await call('GET', '/_tasks?group_by=none')).tasks));
    assert.ok(Array.isArray(await call('GET', '/_cat/tasks?format=json&h=action,task_id,type,running_time,node')));

    const {shards: [shard]} = (await call('GET', `/${items}/_recovery`))[items];
    assert.deepEqual([shard.id, shard.stage, shard.primary, typeof shard.target.name], [0, 'DONE', true, 'string']);
    assert.ok(items in await call('GET', '/_recovery'));
    assert.deepEqual(await call('GET', `/${items}/_recovery?active_only=true`), {});
    const recovered = {index: items, shard: '0', stage: 'done'};
    assert.deepEqual(await call('GET', `/_cat/recovery/${items}?format=json&h=index,shard,stage`), [recovered]);
    assert.ok((await call('GET', '/_cat/recovery?format=json&h=index')).some(row => row.index === items));
    await failure('GET', `/${prefix}none/_recovery`, 404, 'index_not_found_exception');
    assert.deepEqual(await call('GET', `/${items}/_shard_stores`), {indices: {}});
    assert.ok(!(items in (await call('GET', '/_shard_stores')).indices));

    for (const path of ['/_nodes/stats/indices', '/_nodes/_local/stats', '/_nodes/_local/stats/indices']) {
      const [node] = Object.values((await call('GET', path)).nodes);
      assert.ok(node.indices.docs.count >= 48 && node.indices.store.size_in_bytes > 0, path);
    }
    for (const path of ['/_nodes/stats/indices/docs', '/_nodes/_local/stats/indices/docs']) {
      const [node] = Object.values((await call('GET', path)).nodes);
      assert.deepEqual(Object.keys(node.indices), ['docs'], path);
    }

    const name = prefix + 'repo', repo = '/_snapshot/' + name;
    await failure('GET', repo + '/_status', 404, 'repository_missing_exception');
    owned.push(repo);
    await call('PUT', repo, 200, {type: 'fs', settings: {location: prefix + 'files'}});
    assert.deepEqual((await call('GET', '/_cat/repositories?format=json')).filter(row => row.id === name), [{id: name, type: 'fs'}]);
    assert.deepEqual(await call('GET', `/_cat/snapshots/${name}?format=json`), []);
    const {snapshot} = await call('PUT', repo + '/one?wait_for_completion=true', 200, {indices: `${items},${copy}`, include_global_state: false});
    const [row] = await call('GET', `/_cat/snapshots/${name}?format=json`);
    assert.deepEqual(row, {id: 'one', status: 'SUCCESS', start_epoch: String(Math.floor(snapshot.start_time_in_millis / 1000)), start_time: snapshot.start_time.slice(11, 19),
      end_epoch: String(Math.floor(snapshot.end_time_in_millis / 1000)), end_time: snapshot.end_time.slice(11, 19), duration: row.duration,
      indices: '2', successful_shards: '2', failed_shards: '0', total_shards: '2'});
    assert.match(row.duration, /^[\d.]+(ms|s|m)$/);
    for (const path of ['/_snapshot/_status', repo + '/_status']) assert.deepEqual(await call('GET', path), {snapshots: []});
    const {snapshots: [one]} = await call('GET', `${repo}/one/${items}/_status`);
    assert.deepEqual([one.state, Object.keys(one.indices), one.indices[items].shards_stats.done], ['SUCCESS', [items], 1]);
    await call('DELETE', repo + '/one');
    console.log(`tasks, recovery and snapshot tables passed on ${port}`);
  } finally {
    for (const path of owned.reverse()) await fetch('http://127.0.0.1:' + port + path, {method: 'DELETE', signal: AbortSignal.timeout(30000)});
  }
}
