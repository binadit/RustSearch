// Disposable private servers only. Compare exact projected hits and retained ordering.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports=process.argv.slice(2);
assert.ok(ports.length===1 || ports.length===2);
for(const port of ports){
  assert.ok(/^[1-9][0-9]{0,4}$/.test(port) && Number(port)<=65535);
  const base='http://127.0.0.1:'+port+'/rs-source-'+randomUUID();
  async function send(method,path,body,status=200){
    const multi=typeof body==='string';
    const response=await fetch(base+path,{method,signal:AbortSignal.timeout(15000),redirect:'error',
      headers:{'content-type':multi?'application/x-ndjson':'application/json'},
      body:multi?body:JSON.stringify(body)});
    if(response.status!==status)assert.fail(method+' '+path+' '+JSON.stringify(body)+' '+await response.text());
    return response.json();
  }
  const doc={title:'blue boat',rank:1,meta:{label:'a'},tags:['one','two']};
  const cases=[
    [false,undefined],[true,doc],['title',{title:doc.title}],
    [['meta','tags'],{meta:doc.meta,tags:doc.tags}],
    [{includes:['tags'],excludes:['rank']},{tags:doc.tags}],
    [{excludes:['tags','meta']},{rank:1,title:doc.title}],
    [{includes:'missing'},{}],['meta', {meta:doc.meta}]
  ];
  await send('PUT','',{mappings:{properties:{title:{type:'text'},rank:{type:'long'},
    meta:{properties:{label:{type:'keyword'}}},tags:{type:'keyword'}}}});
  try {
    await send('PUT','/_doc/a?refresh=true',doc,201);
    await send('POST','/_search',{_source:{includes:['rank','tags'],excludes:['rank']}},400);
    const queries=cases.map(([source])=>({_source:source,sort:[{rank:'asc'},{_id:'asc'}],query:{term:{tags:'one'}}}));
    function verify(result,i){
      assert.equal(result.hits.total.value,1);
      const [hit]=result.hits.hits;
      assert.equal(hit._id,'a');
      assert.deepEqual(hit.sort,[1,'a']);
      assert.deepEqual(hit._source,cases[i][1]);
    }
    for(const [i,q] of queries.entries())verify(await send('POST','/_search',q),i);
    const batch=await send('POST','/_msearch',queries.map(q=>'{}\n'+JSON.stringify(q)+'\n').join(''));
    assert.equal(batch.responses.length,cases.length);
    batch.responses.forEach(verify);
    assert.deepEqual((await send('GET','/_doc/a'))._source,doc);
    console.log(port,'8 source projections, 8 batch results and unchanged document passed');
  } finally {
    await send('DELETE','');
  }
}
