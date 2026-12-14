// Disposable loopback targets only. Each run owns every generated index and alias.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

async function run(port) {
  assert.match(port,/^[1-9][0-9]{0,4}$/);
  assert.ok(+port<=65535);
  async function send(method,path,body,status=200) {
    const res=await fetch('http://127.0.0.1:'+port+path,{
      method,headers:{'content-type':'application/json'},body:JSON.stringify(body),
      redirect:'error',signal:AbortSignal.timeout(30000)
    });
    const text=await res.text();
    assert.equal(res.status,status,method+' '+path+' returned '+res.status);
    return JSON.parse(text);
  }
  const suffix=randomUUID(), alias='orders-'+suffix;
  const [a,b,c]=['a','b','c'].map(key=>key+'-'+suffix);
  const batch=(...actions)=>send('POST','/_aliases',{actions});
  const add=indices=>({add:{indices,alias,is_write_index:false}});
  const remove=indices=>({remove:{indices,alias}});
  const page={query:{term:{label:'000042'}},sort:[{price:'asc'},{_id:'asc'},{_index:'asc'}]};
  const owned=[];
  let active;
  async function check(expected) {
    const meta=await send('GET','/_alias/'+alias);
    assert.deepEqual(Object.keys(meta).sort(),expected);
    for(const key of expected) assert.equal(meta[key].aliases[alias].is_write_index,false);
    const rows=await send('POST','/'+alias+'/_search',page);
    assert.equal(rows.hits.total.value,2);
    assert.deepEqual(rows.hits.hits.map(h=>h.sort),expected.map(k=>[4,'one',k]));
    assert.equal((await send('GET','/'+alias+'/_count')).count,2);
    assert.deepEqual(Object.keys(await send('GET','/'+alias+'/_mapping')).sort(),expected);
    const stats=await send('GET','/'+alias+'/_stats/docs');
    assert.equal(stats._all.primaries.docs.count,2);
    const cat=await send('GET','/_cat/indices/'+alias+'?format=json&h=i,dc');
    assert.deepEqual(cat.map(row=>row.i).sort(),expected);
    assert.ok(cat.every(row=>row.dc==='1'));
    const aliases=await send('GET','/_cat/aliases/'+alias+'?format=json&h=i,w');
    assert.deepEqual(aliases.map(row=>row.i).sort(),expected);
    assert.ok(aliases.every(row=>row.w==='false'));
    await send('PUT','/'+alias+'/_doc/rejected',{price:7},400);
    assert.equal((await send('GET','/'+alias+'/_count')).count,2);
  }
  try {
    for(const name of [a,b,c]){
      const properties={price:{type:'long'},label:{type:'keyword'}};
      if(name===b) properties.extra={type:'text'};
      await send('PUT','/'+name,{mappings:{properties}});
      owned.push(name);
      await send('PUT','/'+name+'/_doc/one?refresh=true',{price:4,label:'000042'},201);
    }
    await batch(add([b,a]));
    active=[a,b];
    await check(active);
    for(const next of [[b,c],[a,b]]){
      await batch(remove(active),add(next));
      active=next;
      await check(active);
    }
  } finally {
    if(active) await batch(remove(active));
    for(const name of owned) await send('DELETE','/'+name);
  }
  console.log(port,'Multi-read alias, exact filtered sort, blocked writes, cutover and rollback passed');
}
assert.ok(process.argv.length>2,'usage: node benchmarks/multi-alias.mjs PORT [SECOND_PORT]');
for(const port of process.argv.slice(2)) await run(port);
