// Fixed expectations for flattened objects and explicitly nested variants.
// Use only disposable, unauthenticated loopback servers.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const strict = process.argv[2] === '--require-nested';
const ports = process.argv.slice(strict ? 3 : 2);
assert.ok(ports.length === 1 || ports.length === 2,
  'Usage: node benchmarks/nested.mjs [--require-nested] PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port) <= 65535);
}

const variant = (color,size,price,in_stock) => ({color,size,price,in_stock});
const docs = {
  a: {channel:'retail', variants:[variant('black',42,10000,true), variant('white',43,8500,false)]},
  b: {channel:'retail', variants:[variant('black',43,13000,false), variant('black',44,9000,true)]},
  c: {channel:'trade', variants:[variant('black',43,8000,true)]},
  d: {channel:'retail', variants:[variant('white',42,7900,true), variant('white',43,8200,true)]},
  e: {channel:'retail', variants:[{color:'black'}, {size:43,price:9000,in_stock:true}]},
  f: {channel:'trade', variants:null},
  g: {channel:'retail', variants:[]},
  h: {channel:'retail'},
  i: {channel:'retail', variants:[variant('black',43,12000,true), variant('black',43,11000,true)]}
};

const term = (field,value) => ({term:{[field]:value}});
const range = (field,bounds) => ({range:{[field]:bounds}});
const filter = (...clauses) => ({bool:{filter:clauses}});
const nested = query => ({nested:{path:'variants',score_mode:'none',query}});
const retail = term('channel','retail');
const black = term('variants.color','black');
const white = term('variants.color','white');
const size42 = term('variants.size',42);
const size43 = term('variants.size',43);
const larger = range('variants.size',{gte:43,lt:45});
const affordable = range('variants.price',{lt:10000});
const available = term('variants.in_stock',true);

// Expected parent IDs are independent of either query engine.
const flatCases = [
  ['different objects can supply the color and size',filter(black,size43),'abcei'],
  ['price may come from a different size',filter(black,size43,affordable),'abce'],
  ['white 42 includes black 42 with white 43',filter(white,size42),'ad']
];
const nestedCases = [
  ['keyword',nested(black),'abcei'],
  ['integer',nested(size43),'abcdei'],
  ['boolean',nested(term('variants.in_stock',false)),'ab'],
  ['range',nested(larger),'abcdei'],
  ['black 42',nested(filter(black,size42)),'a'],
  ['black 43 excludes split and missing fields',nested(filter(black,size43)),'bci'],
  ['white 42',nested(filter(white,size42)),'d'],
  ['white 43',nested(filter(white,size43)),'ad'],
  ['same price and size',nested(filter(black,size43,affordable)),'c'],
  ['two numeric ranges',nested(filter(black,larger,affordable)),'bc'],
  ['stock applies to this size',nested(filter(black,size43,available)),'ci'],
  ['parent and child filters',filter(retail,nested(filter(black,larger,affordable))),'b'],
  ['duplicate matching children return one parent',filter(retail,nested(filter(black,size43,available))),'i'],
  ['no retail variant meets all conditions',filter(retail,nested(filter(black,size43,affordable))),'']
];

async function probe(port,type) {
  const name = 'rs-' + type + '-' + randomUUID();
  const base = 'http://127.0.0.1:' + port + '/' + name;
  async function send(method,path,body) {
    const bulk = Array.isArray(body);
    const response = await fetch(base + path,{
      method,redirect:'error',signal:AbortSignal.timeout(15000),
      headers:{'content-type':bulk ? 'application/x-ndjson' : 'application/json'},
      body:bulk ? body.map(row=>JSON.stringify(row)+'\n').join('') : JSON.stringify(body)
    });
    return {status:response.status,data:await response.json()};
  }

  const created = await send('PUT','',{mappings:{properties:{
    channel:{type:'keyword'},
    variants:{type,properties:{
      color:{type:'keyword'},size:{type:'long'},price:{type:'long'},in_stock:{type:'boolean'}
    }}
  }}});
  if (type === 'nested' && created.status === 400 &&
      created.data.error?.type === 'illegal_argument_exception' &&
      created.data.error.reason === 'expected object mapping') {
    console.warn(port,'UNSUPPORTED nested mapping (HTTP 400): 0/'+nestedCases.length+
      ' nested cases executed. No same-object support established.');
    if (strict) process.exitCode = 1;
    return;
  }
  assert.equal(created.status,200,'Expected fresh '+type+' mapping');
  try {
    if (type === 'nested') {
      const mapping = await send('GET','/_mapping');
      assert.equal(mapping.status,200);
      assert.equal(mapping.data[name].mappings.properties.variants.type,'nested');
    }
    const rows = Object.entries(docs).flatMap(([id,doc])=>[{index:{_id:id}},doc]);
    const bulk = await send('POST','/_bulk?refresh=true',rows);
    assert.equal(bulk.status,200);
    assert.equal(bulk.data.errors,false);
    assert.equal(bulk.data.items.length,Object.keys(docs).length);
    const cases = type === 'nested' ? nestedCases : flatCases;
    for (const [label,query,ids] of cases) {
      const result = await send('POST','/_search',{query});
      assert.equal(result.status,200,label);
      const {total,hits} = result.data.hits;
      assert.equal(total.value,ids.length,label);
      assert.deepEqual(hits.map(hit=>hit._id).sort(),[...ids],label);
      for (const hit of hits) {
        assert.deepEqual(hit._source,docs[hit._id],label);
        if (type === 'nested') assert.equal(hit._score,0,label);
      }
    }
    if (type === 'object') {
      const unsupported = await send('POST','/_search',{query:nested(filter(black,size43))});
      assert.equal(unsupported.status,400,'nested query must reject a plain object path');
    } else {
      const direct = await send('POST','/_search',{query:black});
      if (!strict && direct.status === 400) {
        console.warn(port,'LIMITATION direct root term on nested field rejected; OpenSearch returns zero hits.');
      } else {
        assert.equal(direct.status,200);
        assert.equal(direct.data.hits.total.value,0,'root query leaked nested field values');
      }
    }
    console.log(port,type,cases.length+'/'+cases.length,'parent ID and source checks passed');
  } finally {
    const cleanup = await send('DELETE','');
    assert.equal(cleanup.status,200);
    assert.equal(cleanup.data.acknowledged,true);
  }
}

for (const port of ports) {
  for (const type of ['object','nested']) {
    try { await probe(port,type); }
    catch (error) {
      console.error(port,type,error.message);
      process.exitCode=1;
    }
  }
}
