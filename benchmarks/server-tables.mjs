// Read-only tables about one or more loopback servers with a single node.
import assert from 'node:assert/strict';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/server-tables.mjs PORT [PORT ...]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(+port <= 65535);
  async function get(path, status = 200) {
    const res = await fetch('http://127.0.0.1:' + port + path, {redirect: 'error', signal: AbortSignal.timeout(30000)});
    assert.equal(res.status, status, `${path} returned ${res.status}`);
    return res.json();
  }
  const {version} = await get('/'), reference = version.distribution === 'opensearch';
  const [node, ...more] = await get('/_cat/nodes?format=json');
  assert.equal(more.length, 0);
  assert.equal(node.cluster_manager, '*');
  assert.ok(typeof node.name === 'string' && node.name.length > 0);
  // Every letter stands for a role: data, ingest and cluster manager.
  for (const role of 'dim') assert.ok(node['node.role'].includes(role), role);
  for (const role of ['cluster_manager', 'data', 'ingest']) assert.ok(node['node.roles'].split(',').includes(role), role);
  assert.deepEqual(await get('/_cat/nodes?format=json&h=n,v,m,r'), [{n: node.name, v: version.number, m: '*', r: node['node.role']}]);
  for (const path of ['/_cat/cluster_manager', '/_cat/master']) {
    const [row, ...others] = await get(path + '?format=json');
    assert.equal(others.length, 0);
    assert.equal(row.node, node.name);
    assert.deepEqual(await get(path + '?format=json&h=id,n'), [{id: row.id, n: node.name}]);
  }
  // Idle and freshly started: nothing waits and nothing is set.
  assert.deepEqual(await get('/_cat/pending_tasks?format=json'), []);
  assert.deepEqual(await get('/_cluster/pending_tasks'), {tasks: []});
  const plugins = await get('/_cat/plugins?format=json&h=name,component,version');
  assert.ok(Array.isArray(plugins));
  const settings = await get('/_cluster/settings');
  assert.deepEqual(Object.keys(settings).sort(), ['persistent', 'transient']);
  if (!reference) {
    assert.deepEqual([plugins, settings], [[], {persistent: {}, transient: {}}]);
    for (const path of ['/_cat/nodes', '/_cat/nodes?format=json&h=heap.percent', '/_cat/plugins?format=json&h=x', '/_cluster/settings?include_defaults=true']) await get(path, 400);
  }
  console.log(port, 'Tables of the node, cluster manager, plugins, tasks and settings passed');
}
