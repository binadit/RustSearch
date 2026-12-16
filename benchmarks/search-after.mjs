// Fixed expectations. Keep every cursor component verbatim, including signed i64 extrema.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const min = -(1n << 63n);
const max = (1n << 63n) - 1n;
const documents = [
  ['z',5], ['b',5], ['a',5], ['dup',[5, 5]], ['array',[10,-10]], ['ø',5],
  ['neg',-20], ['x',11], ['low',min], ['high',max], ['empty',[]], ['none',null], ['absent']
];
const tied = [['a',5],['b',5],['dup',5],['z',5],['ø',5]];
const expected = {
  asc:[['low',min],['neg',-20],['array',-10],...tied,['x',11],['absent',max],['empty',max],['high',max],['none',max]],
  desc:[['high',max],['x',11],['array',10],...tied,['neg',-20],['absent',min],['empty',min],['low',min],['none',min]]
};
const encode = value => JSON.stringify(value,(_,v) => typeof v === 'bigint' ? JSON.rawJSON(String(v)) : v);
const decode = text => JSON.parse(text,(_,v,ctx) =>
  typeof v === 'number' && Number.isInteger(v) && !Number.isSafeInteger(v) ? BigInt(ctx.source) : v);

async function probe(port) {
  assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);
  const base = 'http://127.0.0.1:' + port + '/after-' + randomUUID();
  async function call(method,path,body) {
    const bulk = typeof body === 'string';
    const response = await fetch(base + path,{
      method, redirect:'error', signal:AbortSignal.timeout(15000),
      headers:{'content-type':bulk ? 'application/x-ndjson' : 'application/json'},
      body:bulk ? body : encode(body)
    });
    const data = decode(await response.text());
    assert.ok(response.ok, method + ' ' + path + ' ' + encode(data).slice(0,200));
    return data;
  }
  await call('PUT','',{mappings:{properties:{price:{type:'long'},active:{type:'boolean'}}}});
  try {
    const batch = documents.map(([id,price]) => [id,{price,active:true}]);
    batch.push(['hidden',{price:5,active:false}]);
    const written = await call('POST','/_bulk?refresh=true',batch.flatMap(([id,source]) =>
      [{index:{_id:id}},source]).map(encode).join('\n') + '\n');
    assert.equal(written.errors,false);
    let pages = 0;
    for (const [direction, rows] of Object.entries(expected)) {
      // Tie order differs by engine without an explicit ID. Check both the
      // global key order and each document's chosen value, independently.
      const keys=new Map(rows);
      for(const [from,size] of [[0,20],[2,4],[12,3],[13,1]]){
        const {hits}=await call('POST','/_search',{sort:[{price:direction}],from,size,
          _source:false,query:{term:{active:true}}});
        assert.equal(hits.total.value,rows.length);
        assert.deepEqual(hits.hits.map(h=>h.sort),rows.slice(from,from+size).map(([,value])=>[value]));
        assert.equal(new Set(hits.hits.map(h=>h._id)).size,hits.hits.length);
        for(const hit of hits.hits){
          assert.deepEqual(hit.sort,[keys.get(hit._id)]);
          assert.equal(hit._score,null);
          assert.equal(hit._source,undefined);
        }
      }
      let search_after;
      const sort = [{price:direction},{_id:'asc'}];
      for (let offset=0;offset<=rows.length+1;offset+=2) {
        const {hits,aggregations} = await call('POST','/_search',{
          sort, size:2, search_after, query:{term:{active:true}},
          aggs:{n:{value_count:{field:'price'}}}
        });
        assert.equal(hits.total.value,rows.length);
        assert.equal(aggregations.n.value,12);
        assert.deepEqual(hits.hits.map(h => [h._id,h.sort,h._score]),
          rows.slice(offset,offset+2).map(([id,value]) => [id,[value,id],null]));
        search_after = hits.hits.at(-1)?.sort;
        pages++;
      }
      const result = await call('POST','/_search',{sort, size:1,search_after:[5,'c'],query:{term:{active:true}}});
      assert.equal(result.hits.hits[0]._id,'dup');
    }
    console.log(port, 'OK:',pages,'cursor pages, two absent cursor IDs and eight single-key pages');
  } finally { await call('DELETE',''); }
}
assert.ok(process.argv.length >= 3, 'Usage: node benchmarks/search-after.mjs PORT [SECOND_PORT]');
for (const port of process.argv.slice(2)) await probe(port);
