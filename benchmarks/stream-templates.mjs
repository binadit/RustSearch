// Local, disposable servers only. Compare the explicit timestamp subset.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

async function run(port) {
  assert.match(port, /^\d{1,5}$/);
  const base = 'http://127.0.0.1:' + port;
  const name = 'events-' + randomUUID();
  const template = '/_index_template/' + name;
  const index = '/' + name + '-test';
  const owned = new Set();

  async function request(method, path, body, expected = 200) {
    const response = await fetch(base + path, {
      method, redirect: 'error', signal: AbortSignal.timeout(30000),
      headers: {'Content-Type': 'application/json'}, body: JSON.stringify(body)
    });
    if (method === 'PUT' && response.ok) owned.add(path);
    const result = await response.json();
    assert.equal(response.status, expected, method + ' ' + path + ' returned ' + response.status);
    return result;
  }

  try {
    const mappings = {properties: {'@timestamp': {type: 'date'}}};
    await request('PUT', template, {
      index_patterns: [name + '-*'], priority: 17, data_stream: {}, template: {mappings}
    });
    const data = (await request('GET', template)).index_templates[0].index_template;
    assert.ok(data.data_stream && typeof data.data_stream === 'object');
    assert.equal(data.template.mappings.properties['@timestamp'].type, 'date');
    await request('PUT', index, {}, 400);
    await request('GET', index, undefined, 404);
    console.log(port, 'explicit data stream template and regular index rejection OK');
  } finally {
    for (const path of [...owned].reverse()) await request('DELETE', path);
  }
}

const ports = process.argv.slice(2);
assert.ok(ports.length > 0, 'usage: node benchmarks/stream-templates.mjs PORT [SECOND_PORT]');
for (const port of ports) await run(port);
