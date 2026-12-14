// Fixed expectations for both engines. Inspect only stable response fields.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length);
for (const port of ports) {
  assert.match(port,/^\d+$/);
  const base = 'http://127.0.0.1:' + port + '/writes-' + randomUUID();
  async function send(method, path, status, value) {
    const bulk = Array.isArray(value);
    const response = await fetch(base + path, {method, signal:AbortSignal.timeout(15000),
      headers:{'content-type':bulk ? 'application/x-ndjson' : 'application/json'},
      body:bulk ? value.map(row => JSON.stringify(row)).join('\n') + '\n' : JSON.stringify(value)});
    assert.equal(response.status,status,method + ' ' + path);
    return response.json();
  }
  await send('PUT','',200,{mappings:{properties:{
    brand:{type:'keyword'}, model:{type:'keyword'}, price:{type:'long'}
  }}});
  try {
    await send('GET','/_doc/missing',404);
    const items = [{brand:'A',model:'X',price:1},{price:'invalid'},
      {brand:'A',model:'X',price:3},{brand:'A',model:'Y',price:4},{brand:'A',price:5}];
    const batch = items.flatMap((item,i) => [{index:{_id:String(i)}},item]);
    for (const ok of [201,200]) {
      const result = await send('POST','/_bulk?refresh=true',200,batch);
      assert.equal(result.errors,true);
      assert.deepEqual(result.items.map(v => v.index.status),[ok,400,ok,ok,ok]);
      assert.equal(result.items[1].index.error.type,'mapper_parsing_exception');
      await send('GET','/_doc/1',404);
      assert.deepEqual((await send('GET','/_doc/2',200))._source,items[2]);
    }
    const result = await send('POST','/_search',200,{size:0,aggs:{
      brands:{terms:{field:'brand'},aggs:{models:{cardinality:{field:'model'}}}}
    }});
    const buckets = result.aggregations.brands.buckets;
    assert.deepEqual(buckets.map(b => [b.key,b.doc_count,b.models.value]),[['A',4,2]]);
    for (const [query,count] of [
      [{ids:{values:['0','0','4','missing']}},2],
      [{terms:{model:['X','X','unknown']}},2],
      [{terms:{price:[1,3,5]}},3],
      [{terms:{model:[]}},0],
      [{bool:{filter:[{terms:{model:['X','Y']}},{ids:{values:['0','4']}}]}},1],
    ]) {
      assert.equal((await send('POST','/_count',200,{query})).count,count);
    }
    await send('DELETE','/_doc/2',200);
    await send('DELETE','/_doc/2',404);
    console.log(port, 'partial writes, retries, missing values, cardinality, ID sets, terms and deletion passed');
  } finally {
    await send('DELETE','',200);
  }
}
