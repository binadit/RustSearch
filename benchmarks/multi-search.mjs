// Disposable loopback targets only. Each run owns two exact test names.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

async function probe(port) {
  const suffix = randomUUID();
  const jan = 'jan-' + suffix, feb = 'feb-' + suffix;
  const owned = [];
  async function send(method, path, status, body) {
    const response = await fetch('http://127.0.0.1:' + port + path, {
      method, headers: {'content-type':'application/json'}, body: JSON.stringify(body),
      redirect: 'error', signal: AbortSignal.timeout(30000)
    });
    const text = await response.text();
    assert.equal(response.status, status, method + ' ' + path + ' returned ' + response.status);
    return text ? JSON.parse(text) : {};
  }
  try {
    for (const [index, values] of [[jan, [7, [8, -4], 7]], [feb, [7, 5, null]]]) {
      await send('PUT', '/' + index, 200, {mappings:{properties:{price:{type:'long'},label:{type:'keyword'}}}});
      owned.push(index);
      for (const [pos, id] of ['a','b','z'].entries()) {
        await send('PUT', '/' + index + '/_doc/' + id, 201, {price:values[pos],label:id==='a'?['Blå','Blå','Blue']:id==='b'&&index===feb?'Blå':'blå'});
      }
      await send('POST', '/' + index + '/_refresh', 200);
    }
    const ties = [[7,'a',feb],[7,'a',jan],[7,'z',jan]];
    for (const [order, expected] of [
      ['asc', [[-4,'b',jan],[5,'b',feb],...ties]],
      ['desc', [[8,'b',jan],...ties,[5,'b',feb]]]
    ]) {
      for (const [from,size] of [[0,5],[1,3],[4,1],[0,0]]) {
        const path = '/' + (from ? feb + ',' + jan : jan + '%2C' + feb) + '/_search';
        const body = {query:{match_all:{}},sort:[{price:order},{_id:'asc'},{_index:'asc'}],from,size};
        const result = await send('POST', path, 200, body);
        assert.equal(result._shards.successful,2);
        assert.equal(result._shards.failed,0);
        assert.deepEqual(result.hits.total,{value:6,relation:'eq'});
        assert.deepEqual(result.hits.hits.map(hit => hit.sort),expected.slice(from,from + size));
      }
    }
    for(const [label,expected] of [['Blå',[[5,'b',feb],[7,'a',feb],[7,'a',jan]]],['Blå ',[]]]) {
      for(const [from,size] of [[0,0],[0,3],[1,1],[9,1]]) {
        const path='/'+jan+','+feb+'/_search';
        const body={query:{term:{label}},sort:[{price:'asc'},{_id:'asc'},{_index:'asc'}],from,size};
        const {hits}=await send('POST',path,200,body);
        assert.deepEqual(hits.total,{value:expected.length,relation:'eq'});
        assert.deepEqual(hits.hits.map(hit=>hit.sort),expected.slice(from,from+size));
      }
    }
    console.log(port, 'Global pages, exact keyword terms, equal IDs, multivalued long sort and totals passed');
  } finally {
    const cleanup = await Promise.allSettled(owned.map(index => send('DELETE', '/' + index, 200)));
    assert.ok(cleanup.every(item => item.status === 'fulfilled'), 'Test index cleanup failed');
  }
}
assert.ok(process.argv.length > 2, 'usage: node benchmarks/multi-search.mjs PORT [SECOND_PORT]');
for (const port of process.argv.slice(2)) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  await probe(port);
}
