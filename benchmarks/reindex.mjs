// Disposable local CLI instances only. Compare the synchronous copy workflow.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length === 1 || ports.length === 2, 'Pass PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port)<=65535);
}

for (const port of ports) {
  const base='http://127.0.0.1:'+port;
  const source='reindex-'+randomUUID();
  const target=source+'-copy';
  const send=async(method,path,status,body)=>{
    const response=await fetch(base+'/'+path,{method,headers:{'content-type':'application/json'},
      redirect:'error',signal:AbortSignal.timeout(30000),body:JSON.stringify(body)});
    const text=await response.text();
    assert.equal(response.status,status,method+' '+path+' '+text.slice(0,200));
    return text ? JSON.parse(text) : null;
  };
  const names=[];
  try {
    await send('PUT',source,200,{mappings:{properties:{name:{type:'keyword'},amount:{type:'long'}}}});
    names.push(source);
    await send('HEAD',target,404);
    const original={name:'east',amount:3};
    const updated={name:'west',amount:8};
    await send('PUT',source+'/_doc/a',201,original);
    await send('PUT',source+'/_doc/b',201,original);
    await send('PUT',source+'/_doc/c',201,original);
    await send('PUT',source+'/_doc/a',200,updated);
    await send('DELETE',source+'/_doc/c?refresh=true',200);
    const result=await send('POST','_reindex?refresh=true&wait_for_completion=true',200,
      {source:{index:source},dest:{index:target}});
    names.push(target);
    for (const [field,expected] of Object.entries({
      total:2,created:2,updated:0,deleted:0,noops:0,version_conflicts:0,timed_out:false,failures:[]
    })) assert.deepEqual(result[field],expected,field);
    assert.ok(result.batches>0);
    assert.equal((await send('GET',target+'/_count',200)).count,2);
    await send('PUT',source+'/_doc/a?refresh=true',200,original);
    assert.deepEqual(await send('GET',target+'/_source/a',200),updated);
    assert.deepEqual(await send('GET',target+'/_source/b',200),original);
    await send('GET',target+'/_doc/c',404);
    console.log(port,'Reindex passed: two live documents, one replacement, one deletion and independent source writes');
  } finally {
    for (const name of names.reverse()) await send('DELETE',name,200);
  }
}
