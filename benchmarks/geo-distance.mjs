// Fixed points and radii with margin for different coordinate encodings.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const stores=[
  ['a','52.37,4.90'],['b','52.38,4.90'],['c','52.09,5.12'],
  ['d','0,179.9'],['e','0,-179.9'],['f','89.95,0'],['g','89.95,180'],
  ['h','-33.86,151.21'],['i',null],['j',undefined],['k','52.37,4.90']
];
async function probe(port){
  assert.ok(/^[1-9]\d{0,4}$/.test(port) && +port<=65535);
  const base='http://127.0.0.1:'+port;
  const index='/geo-'+randomUUID();
  async function send(method,path,body){
    const bulk=typeof body==='string';
    const response=await fetch(base+path,{method,signal:AbortSignal.timeout(15000),redirect:'error',
      headers:{'content-type':bulk?'application/x-ndjson':'application/json'},
      body:bulk?body:JSON.stringify(body)});
    assert.equal(response.status,200,method+' '+path+' returned '+response.status);
    return response.json();
  }
  const info=await send('GET','/');
  const os=info.version.distribution==='opensearch';
  assert.ok(os || info.name==='RustSearch');
  await send('PUT',index,{mappings:{properties:{
    location:{type:os?'geo_point':'keyword'},brand:{type:'keyword'},rank:{type:'long'}
  }}});
  try{
    const bulk=stores.flatMap(([id,location],rank)=>[{index:{_id:id}},
      {location,rank,brand:id==='a'?'other':'demo'}]);
    const written=await send('POST',index+'/_bulk?refresh=true',bulk.map(x=>JSON.stringify(x)).join('\n')+'\n');
    assert.equal(written.errors,false);
    const cases=[
      [52.37,4.9,'500m','ak'],[52.37,4.9,'2km','abk'],[52.37,4.9,'50km','abck'],
      [0,179.9,'30km','de'],[0,-179.9,'20km','e'],[89.95,0,'12km','fg'],
      [-33.86,151.21,'100m','h'],[0,0,'1km',''],[52.37,4.9,'2km','bk',true]
    ];
    for(const [lat,lon,distance,expected,brand] of cases){
      const filter=[{geo_distance:{distance,location:{lat,lon}}}];
      if(brand)filter.push({term:{brand:'demo'}});
      for(const [from,size] of [[0,20],[1,1],[0,0]]){
        const {hits}=await send('POST',index+'/_search',{
          from,size,sort:[{rank:'asc'}],query:{bool:{filter}}
        });
        assert.equal(hits.total.value,expected.length);
        assert.deepEqual(hits.hits.map(hit=>hit._id),[...expected].slice(from,from+size));
      }
    }
    console.log(port,os?'geo_point':'keyword','27 distance, filter and page checks passed');
  } finally {await send('DELETE',index);}
}
assert.ok(process.argv.length>=3);
for(const port of process.argv.slice(2))await probe(port);
