// Exercise checked stock updates on a disposable loopback index.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/increment.mjs PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port) <= 65535);
  const base = 'http://127.0.0.1:' + port + '/increment-' + randomUUID();
  const doc = '/_doc/0001';
  const update = '/_update/0001';

  async function send(method, path, body, revision) {
    const suffix = revision ? '?' + new URLSearchParams({
      if_seq_no: revision._seq_no,
      if_primary_term: revision._primary_term
    }) : '';
    const response = await fetch(base + path + suffix, {
      method, redirect: 'error', signal: AbortSignal.timeout(15000),
      headers: {'Content-Type': 'application/json'}, body: JSON.stringify(body)
    });
    return {status: response.status, data: await response.json()};
  }

  function expect(reply, status) {
    assert.equal(reply.status, status, JSON.stringify(reply));
    if (status === 409) {
      assert.equal(reply.data.error.type, 'version_conflict_engine_exception');
    }
    return reply.data;
  }

  function token(data, previous) {
    const {_seq_no, _primary_term} = data;
    assert.ok(Number.isSafeInteger(_seq_no) && _seq_no >= 0, 'missing or invalid _seq_no');
    assert.ok(Number.isSafeInteger(_primary_term) && _primary_term > 0, 'missing or invalid _primary_term');
    if (previous) assert.ok(_seq_no > previous._seq_no, 'write reused a sequence number');
    return {_seq_no, _primary_term};
  }

  async function verify(revision, source) {
    const read = expect(await send('GET', doc), 200);
    assert.deepEqual(token(read), revision);
    assert.deepEqual(read._source, source);
  }

  expect(await send('PUT', '', {mappings: {properties: {
    stock:{type:'long'}, product:{type:'keyword'}
  }}}),200);
  const source = 'ctx._source.stock += params.delta';
  const increment = delta => ({script:{source,params:{delta}}});
  try {
    const initial = {product:'Shoe',stock:10};
    const first = token(expect(await send('PUT',doc,initial),201));
    const decrease = {...increment(-3)};
    decrease.script.lang='painless';
    const changed = expect(await send('POST',update,decrease,first),200);
    assert.equal(changed.result,'updated');
    assert.equal(changed._version,2);
    const second = token(changed,first);
    await verify(second,{...initial,stock:7});
    expect(await send('POST',update,decrease,first),409);
    await verify(second,{...initial,stock:7});

    const pair = await Promise.all([2,5].map(delta=>send('POST',update,increment(delta),second)));
    assert.deepEqual(pair.map(r=>r.status).sort(),[200,409]);
    const winner=pair.findIndex(r=>r.status===200);
    const third=token(expect(pair[winner],200),second);
    const stock=7+[2,5][winner];
    await verify(third,{...initial,stock});

    const add={script:{source:'ctx._source.stock+=params.delta;',params:{delta:1}}};
    const fourth=token(expect(await send('POST',update,add),200),third);
    await verify(fourth,{...initial,stock:stock+1});
    const fifth=token(expect(await send('POST',update,add),200),fourth);
    await verify(fifth,{...initial,stock:stock+2});
    const sixth=token(expect(await send('POST',update,increment(0)),200),fifth);
    await verify(sixth,{...initial,stock:stock+2});
    expect(await send('POST','/_update/missing',increment(1)),404);
    console.log(port, 'stock increments, guarded race, stale retry, unguarded replay, zero and missing document passed');
  } finally {
    expect(await send('DELETE',''),200);
  }
}
