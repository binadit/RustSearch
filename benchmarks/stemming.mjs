// Fixed expectations for short terms only. Snowball versions can differ.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

async function check(port,reference) {
  assert.ok(/^[1-9][0-9]{0,4}$/.test(port) && Number(port)<=65535);
  const name='stemming-'+randomUUID();
  const base='http://127.0.0.1:'+port+'/'+name;
  async function send(method,path,body,status=200) {
    const response=await fetch(base+path,{
      method,redirect:'error',signal:AbortSignal.timeout(15000),
      headers:{'content-type':'application/json'},body:JSON.stringify(body)
    });
    assert.equal(response.status,status,method+' '+path+' returned '+response.status);
    return response.json();
  }
  const properties={plain:{type:'text'}};
  const analysis={
    tokenizer:{splitter:{type:'pattern',pattern:'[^\\p{L}\\p{N}]+'}},
    filter:{},analyzer:{}
  };
  const profiles=[
    ['nl','Dutch','Boeken 🐱 planten',[['boek',0,6,0],['plant',10,17,1]]],
    ['en','English','Running 🐱 shoes',[['run',0,7,0],['shoe',11,16,1]]]
  ];
  for (const [field,language] of profiles) {
    const analyzer='rs_'+field+'_stem_v1';
    properties[field]={type:'text',analyzer,fields:{keyword:{type:'keyword'}}};
    analysis.filter[field]={type:'snowball',language};
    analysis.analyzer[analyzer]={type:'custom',tokenizer:'splitter',filter:['lowercase',field]};
  }
  const definition={mappings:{properties}};
  if(reference) definition.settings={analysis};
  await send('PUT','',definition);
  try {
    const source={nl:'Boeken planten',en:'Running shoes',plain:'Boeken planten Running shoes'};
    await send('PUT','/_doc/1',source,201);
    await send('POST','/_refresh');
    const mapping=(await send('GET','/_mapping'))[name].mappings.properties;
    for(const [field,,text,expected] of profiles) {
      const analyzer=properties[field].analyzer;
      assert.equal(mapping[field].analyzer,analyzer);
      for(const spec of [{field},{analyzer}]) {
        const {tokens}=await send('POST','/_analyze',{...spec,text});
        assert.deepEqual(tokens.map(t=>[t.token,t.start_offset,t.end_offset,t.position]),expected);
      }
    }
    const cases=[
      [{match:{nl:'boek'}},1],[{match:{en:'run'}},1],
      [{match:{plain:'boek'}},0],[{match:{plain:'run'}},0],
      [{match_phrase:{nl:'boek plant'}},1],[{match_phrase:{en:'run shoe'}},1],
      [{match_phrase:{en:'shoe run'}},0],
      [{term:{'nl.keyword':source.nl}},1],[{term:{'nl.keyword':'boek plant'}},0],
      [{term:{'en.keyword':source.en}},1],[{term:{'en.keyword':'run shoe'}},0],
      [{multi_match:{fields:['plain','nl^2','en'],query:'run'}},1]
    ];
    for(const [query,count] of cases) {
      const {hits}=await send('POST','/_search',{query});
      assert.equal(hits.total.value,count,JSON.stringify(query));
      if(count) assert.deepEqual(hits.hits[0]._source,source);
    }
    console.log(port, 'Dutch and English stemming, mappings, four token streams and',cases.length,'queries passed');
  } finally {
    await send('DELETE','');
  }
}
assert.ok([3,4].includes(process.argv.length),'Usage: node benchmarks/stemming.mjs RUST_PORT [OPENSEARCH_PORT]');
await check(process.argv[2],false);
if(process.argv[3]) await check(process.argv[3],true);
