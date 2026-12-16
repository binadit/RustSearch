import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

// Keep lengths below fieldnorm quantization. Compare order and within-query
// ratios, since Lucene and Tantivy can differ by a constant score multiplier.
const profiles=[[1.2,0],[1.2,1],[0,0.75],[3,0.5]];
const texts=['boat','boat boat boat blue red green yellow','harbor'];
const reference=[];
for(const [position,port] of process.argv.slice(2).entries()){
  assert.ok(/^[1-9]\d{0,4}$/.test(port) && +port<=65535 && position<=1);
  const native=position===1;
  for(const [i,[k1,b]] of profiles.entries()){
    const url='http://127.0.0.1:'+port+'/bm-'+randomUUID();
    async function call(method,path,body,status=200){
      const res=await fetch(url+path,{method,headers:{'content-type':'application/json'},
        body:JSON.stringify(body),redirect:'error',signal:AbortSignal.timeout(15000)});
      assert.equal(res.status,status,method+' '+path+' got '+res.status);
      return res.json();
    }
    const title={type:'text'};
    const spec={mappings:{properties:{title}}};
    if(native){
      spec.settings={index:{number_of_shards:1,similarity:{custom_bm:{type:'BM25',k1,b}}}};
      title.similarity='custom_bm';
    }
    await call('PUT','',spec);
    try{
      for(const [id,text] of texts.entries()){
        await call('PUT','/_create/'+id+'?refresh=true',{title:text},201);
      }
      const options={query:'boat'};
      if(!native)options.rustsearch_bm25={k1,b};
      const query={match:{title:options}};
      const {hits}=await call('POST','/_search',{query});
      assert.equal(hits.total.value,2);
      const scores=Object.fromEntries(hits.hits.map(hit=>[hit._id,hit._score]));
      const ratio=scores['1']/scores['0'];
      const expected=(tf,dl)=>tf/(tf+k1*(1-b+b*dl/3));
      assert.ok(Math.abs(ratio-expected(3,7)/expected(1,1))<1e-5);
      if(native)assert.ok(Math.abs(ratio-reference[i])<1e-5);
      else reference.push(ratio);
      if(k1!==0)assert.equal(hits.hits[0]._id,ratio>1?'1':'0');
      const detail=await call('POST','/_explain/1',{query});
      assert.ok(Math.abs(detail.explanation.value/scores['1']-1)<1e-5);
    }finally{await call('DELETE','')}
  }
  console.log(port,profiles.length,'BM25 profiles verified for ordering, ratios and explanations');
}
