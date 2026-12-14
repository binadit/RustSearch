// Exercise optimistic concurrency on a disposable loopback index.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/revisions.mjs PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port) <= 65535);
  const base = 'http://127.0.0.1:' + port + '/revisions-' + randomUUID();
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
    owner: {type: 'keyword'}, open: {type: 'boolean'}
  }}}), 200);
  try {
    const initial = {owner: 'unassigned', open: true};
    const first = token(expect(await send('PUT', doc, initial), 201));
    await verify(first, initial);

    // Both clients read the same revision. Either writer may win, never both.
    const candidates = [{owner: 'alpha', open: true}, {owner: 'beta', open: true}];
    const race = await Promise.all(candidates.map(body => send('PUT', doc, body, first)));
    assert.deepEqual(race.map(r => r.status).sort(), [200, 409], JSON.stringify(race));
    const winner = race.findIndex(r => r.status === 200);
    const second = token(expect(race[winner], 200), first);
    expect(race[1 - winner], 409);
    await verify(second, candidates[winner]);

    // Check both parts of the token independently, including a stale delete.
    expect(await send('PUT', doc, initial, {...second, _primary_term: second._primary_term + 1}), 409);
    expect(await send('POST', update, {doc: {owner: 'stale'}}, first), 409);
    expect(await send('DELETE', doc, undefined, first), 409);
    await verify(second, candidates[winner]);

    const third = token(expect(await send('POST', update, {doc: {open: false}}, second), 200), second);
    expect(await send('DELETE', doc, undefined, second), 409);
    await verify(third, {...candidates[winner], open: false});
    const deleted = token(expect(await send('DELETE', doc, undefined, third), 200), third);
    expect(await send('GET', doc), 404);

    // Reusing a business ID must not revive an old conditional write.
    const recreated = token(expect(await send('PUT', doc, initial), 201), deleted);
    expect(await send('PUT', doc, candidates[winner], third), 409);
    await verify(recreated, initial);
    const bulk = async rows => {
      const response=await fetch(base+'/_bulk?refresh=true',{method:'POST',redirect:'error',
        signal:AbortSignal.timeout(15000),headers:{'Content-Type':'application/x-ndjson'},
        body:rows.map(row=>JSON.stringify(row)).join('\n')+'\n'});
      const data=await response.json();
      assert.equal(response.status,200,JSON.stringify(data));
      return data;
    };
    const meta=rev=>({_id:'0001',if_seq_no:rev._seq_no,if_primary_term:rev._primary_term});
    const mixed=await bulk([{index:meta(third)}, {owner:'stale'}, {index:{_id:'0002'}},initial]);
    assert.equal(mixed.errors,true);
    assert.equal(mixed.items[0].index.status,409);
    const secondDoc=token(mixed.items[1].index);
    await verify(recreated,initial);
    const change=await bulk([{index:meta(recreated)},{owner:'updated',open:false},
      {delete:{...meta(secondDoc),_id:'0002'}}]);
    assert.equal(change.errors,false);
    const changed=token(change.items[0].index,recreated);
    token(change.items[1].delete,secondDoc);
    await verify(changed,{owner:'updated',open:false});
    expect(await send('GET','/_doc/0002'),404);
    const staleDelete=await bulk([{delete:meta(recreated)}]);
    assert.equal(staleDelete.items[0].delete.status,409);
    await verify(changed,{owner:'updated',open:false});
    console.log(port, 'Conditional bulk index and delete passed');
    console.log(port, 'Revision checks passed: concurrent PUT, stale tokens, partial update, delete and ID reuse');
  } finally {
    expect(await send('DELETE', ''), 200);
  }
}
