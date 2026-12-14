// Fixed OpenSearch 3.9.0 version traces. Only use disposable loopback servers.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {isDeepStrictEqual} from 'node:util';

const args = process.argv.slice(2);
const full = args[0] === '--full';
const ports = full ? args.slice(1) : args;
assert.ok(ports.length === 1 || ports.length === 2,
  'Usage: node benchmarks/versions.mjs [--full] PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port) <= 65535);
}

// Each row: operation, requested version (null = implicit), status, returned version.
// A changed step number makes a successful equal-version overwrite observable.
const internal = [
  ['index',null,201,1], ['index',null,200,2], ['delete',null,200,3],
  ['index',null,201,4], ['delete',null,200,5], ['delete',null,404,6], ['index',null,201,7]
];
const traces = full ? {
  internal,
  external: [
    ['index',5,201,5], ['index',5,409,null], ['index',4,409,null], ['index',7,200,7],
    ['delete',6,409,null], ['delete',7,409,null], ['delete',8,200,8], ['delete',8,409,null],
    ['index',7,409,null], ['index',8,409,null], ['index',9,201,9]
  ],
  external_gte: [
    ['index',5,201,5], ['index',5,200,5], ['index',4,409,null], ['index',7,200,7],
    ['delete',6,409,null], ['delete',7,200,7], ['delete',8,404,8], ['delete',8,404,8],
    ['index',7,409,null], ['index',8,201,8], ['index',9,200,9]
  ]
} : {internal: internal.slice(0,3)};

async function run(port) {
  const name = 'rs-versions-' + randomUUID();
  const base = 'http://127.0.0.1:' + port + '/' + name;
  async function send(method, path, body) {
    const bulk = Array.isArray(body);
    const response = await fetch(base + path, {
      method, redirect:'error', signal:AbortSignal.timeout(15000),
      headers:{'content-type':bulk ? 'application/x-ndjson' : 'application/json'},
      body:bulk ? body.map(line => JSON.stringify(line)+'\n').join('') : JSON.stringify(body)
    });
    return {status:response.status, data:await response.json()};
  }

  let checks = 0;
  let failures = 0;
  const created = await send('PUT','',{mappings:{properties:{step:{type:'long'}}}});
  assert.equal(created.status,200,'Expected a new disposable index');
  try {
    for (const transport of ['single','bulk']) {
      for (const [mode,steps] of Object.entries(traces)) {
        const id = transport + '-' + mode;
        const path = '/_doc/' + id;
        let live = null;
        for (const [i,[op,input,status,version]] of steps.entries()) {
          const source = op === 'index' ? {step:i+1} : undefined;
          const options = input === null ? {} : {version:input,version_type:mode};
          let reply;
          let validEnvelope = true;
          if (transport === 'bulk') {
            const rows = [{[op]:{_id:id,...options}}];
            if (source) rows.push(source);
            reply = await send('POST','/_bulk',rows);
            const item = reply.data.items?.[0]?.[op];
            validEnvelope = reply.status === 200 && reply.data.items?.length === 1 &&
              item?._id === id && reply.data.errors === (status === 409);
            if (item) reply = {status:item.status,data:item};
          } else {
            const suffix = input === null ? '' : '?' + new URLSearchParams(options);
            reply = await send(source ? 'PUT' : 'DELETE',path + suffix,source);
          }

          if (status !== 409) live = source ? {version,source} : null;
          const read = await send('GET',path);
          const outcome = status === 409 ? 'version_conflict_engine_exception' :
            status === 404 ? 'not_found' : status === 201 ? 'created' : source ? 'updated' : 'deleted';
          const expected = [status,version,outcome];
          const actual = [reply.status,reply.data._version ?? null,reply.data.error?.type ?? reply.data.result];
          const validRead = read.data._id === id && read.data.found === !!live &&
            read.status === (live ? 200 : 404) && read.data._version === live?.version &&
            isDeepStrictEqual(read.data._source,live?.source);
          checks++;
          if (!validEnvelope || !validRead || !isDeepStrictEqual(expected,actual)) {
            failures++;
            console.error(JSON.stringify({port,id,step:i+1,op,input,expected,actual,validEnvelope,validRead}));
          }
        }
      }
    }
  } finally {
    const cleanup = await send('DELETE','');
    assert.equal(cleanup.status,200,'Disposable index cleanup failed');
    assert.equal(cleanup.data.acknowledged,true);
  }
  console.log(port,full ? 'full' : 'baseline',checks-failures+'/'+checks,'version and readback checks passed');
  if (failures) process.exitCode = 1;
}

// Do not stop at the first discrepancy: both traces must be observable.
for (const port of ports) await run(port);
