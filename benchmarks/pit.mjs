// Fixed expectations. Keep every cursor component verbatim, including signed i64 extrema.
import {request} from 'node:http';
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
  const base = 'http://127.0.0.1:' + port;
  const index='/pit-' + randomUUID();
  async function call(method,path,body) {
    if (method === 'GET' && body) {
      const payload = encode(body);
      return new Promise((resolve,reject) => {
        const req = request(base + path, {method, signal:AbortSignal.timeout(15000),
          headers:{'content-type':'application/json','content-length':Buffer.byteLength(payload)}},
          response => {
            const chunks = [];
            response.on('data',chunk => chunks.push(chunk)).on('error',reject).on('end',() => {
              try {
                assert.equal(response.statusCode,200);
                resolve(decode(Buffer.concat(chunks).toString()));
              } catch (error) { reject(error); }
            });
          });
        req.on('error',reject).end(payload);
      });
    }
    const bulk = typeof body === 'string';
    const response = await fetch(base + (path.startsWith('/_search') || path.startsWith(index) ? path : index + path),{
      method, redirect:'error', signal:AbortSignal.timeout(15000),
      headers:{'content-type':bulk ? 'application/x-ndjson' : 'application/json'},
      body:bulk ? body : encode(body)
    });
    const data = decode(await response.text());
    assert.ok(response.ok, method + ' ' + path + ' ' + response.status);
    return data;
  }
  await call('PUT','',{mappings:{properties:{price:{type:'long'},active:{type:'boolean'}}}});
  let id;
  try {
    const written = await call('POST','/_bulk?refresh=true',documents.flatMap(([key,price]) =>
      [{index:{_id:key}},{price,active:true}]).map(encode).join('\n') + '\n');
    assert.equal(written.errors,false);
    const opened=await call('POST',index+'/_search/point_in_time?keep_alive=60s');
    id=opened.pit_id;
    assert.equal(typeof id,'string');
    let pages=0;
    for (const [direction, rows] of Object.entries(expected)) {
      let search_after;
      const sort=[{price:direction},{_id:'asc'}];
      for (let offset=0;offset<=rows.length+1;offset+=2) {
        const response=await call(pages%2?'GET':'POST','/_search',{pit:{id},sort,size:2,search_after,query:{match_all:{}}});
        id=response.pit_id ?? id;
        const {hits}=response;
        assert.equal(hits.total.value,rows.length);
        assert.deepEqual(hits.hits.map(h => [h._id,h.sort,h._score]),
          rows.slice(offset,offset+2).map(([key,value]) => [key,[value,key],null]));
        for(const hit of hits.hits) assert.equal(hit._source.active,true);
        search_after=hits.hits.at(-1)?.sort;
        if(++pages===1){
          await call('PUT','/_doc/a?refresh=true',{price:100,active:false});
          await call('DELETE','/_doc/b?refresh=true');
          await call('PUT','/_doc/new?refresh=true',{price:0,active:false});
          const current=await call('GET','/_doc/a');
          assert.equal(current._source.price,100);
        }
      }
    }
    // The list only grows by what this run opens. Other sessions stay open.
    const listed=(await call('GET','/_search/point_in_time/_all')).pits.find(pit => pit.pit_id === id);
    assert.deepEqual([listed.creation_time,listed.keep_alive],[opened.creation_time,60000]);
    const closed=await call('DELETE','/_search/point_in_time',{pit_id:[id]});
    id=undefined;
    assert.equal(closed.pits[0].successful,true);
    // On a disposable server nothing else is open.
    id=(await call('POST',index+'/_search/point_in_time?keep_alive=30s')).pit_id;
    const {pits}=await call('DELETE','/_search/point_in_time/_all');
    assert.deepEqual(pits,[{successful:true,pit_id:id}]);
    id=undefined;
    assert.deepEqual((await call('GET','/_search/point_in_time/_all')).pits,[]);
    console.log(port, pages, 'stable PIT pages across updates, deletions and inserts');
  } finally {
    try { if(id) await call('DELETE','/_search/point_in_time',{pit_id:[id]}); }
    finally {await call('DELETE','');}
  }
}
assert.ok(process.argv.length >= 3, 'Usage: node benchmarks/pit.mjs PORT [SECOND_PORT]');
for (const port of process.argv.slice(2)) await probe(port);
