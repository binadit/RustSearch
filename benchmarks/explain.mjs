// Compare matches and each engine's own search score. No cross-engine score equality.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {request} from 'node:http';

const ports = process.argv.slice(2);
assert.ok(ports.length === 1 || ports.length === 2, 'Pass PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port)<=65535);
}

function checkTree(node) {
  assert.ok(Number.isFinite(node.value));
  assert.ok(typeof node.description==='string' && node.description.length);
  assert.ok(Array.isArray(node.details));
  for (const child of node.details) checkTree(child);
}

for (const port of ports) {
  const name='rs-explain-'+randomUUID();
  function send(method, path, status, value) {
    const body=value ? JSON.stringify(value) : '';
    return new Promise((resolve,reject)=>{
      const req=request({
        host:'127.0.0.1',port:Number(port),method,path:'/'+name+path,agent:false,
        signal:AbortSignal.timeout(15000),
        headers:{'content-type':'application/json','content-length':Buffer.byteLength(body)}
      },async response=>{
        try {
          let text='';
          response.setEncoding('utf8');
          for await (const chunk of response) {
            text+=chunk;
            assert.ok(text.length<=1048576);
          }
          assert.equal(response.statusCode,status,method+' '+path);
          resolve(JSON.parse(text));
        } catch (error) { reject(error); }
      });
      req.on('error',reject);
      req.end(body);
    });
  }
  await send('PUT','',200,{mappings:{properties:{subject:{type:'text'},open:{type:'boolean'}}}});
  try {
    await send('PUT','/_doc/a',201,{subject:'printer offline',open:true});
    await send('PUT','/_doc/b?refresh=true',201,{subject:'storage full',open:false});
    let checks=0;
    for (const query of [
      {match:{subject:'printer'}},
      {match_phrase:{subject:'printer offline'}},
      {bool:{filter:{term:{open:true}}}},
      {bool:{must:{match:{subject:'printer'}},filter:{term:{open:true}}}}
    ]) {
      const hits=(await send('POST','/_search',200,{query})).hits.hits;
      assert.deepEqual(hits.map(hit=>hit._id),['a']);
      for(const method of ['GET','POST']) {
        for(const id of ['a','b','missing']) {
          const result=await send(method,'/_explain/'+id,id==='missing'?404:200,{query});
          assert.equal(result._index,name);
          assert.equal(result._id,id);
          assert.equal(result.matched,id==='a');
          assert.ok(!('_source' in result));
          if(id==='missing') assert.ok(!('explanation' in result));
          else {
            checkTree(result.explanation);
            const expected=id==='a'?hits[0]._score:0;
            assert.ok(Math.abs(result.explanation.value-expected)<=1e-6);
          }
          checks++;
        }
      }
    }
    await send('POST','/_explain/a',400,{});
    console.log(port,checks+' match, score, absence and tree checks plus missing query rejection passed');
  } finally {
    await send('DELETE','',200);
  }
}
