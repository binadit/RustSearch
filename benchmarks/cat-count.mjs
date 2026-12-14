// Use idle disposable loopback servers. Global counts require a stable baseline.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/cat-count.mjs PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(+port <= 65535);
  async function call(path, method = 'GET', body, status = 200, headers = {}) {
    const res = await fetch('http://127.0.0.1:' + port + path, {
      method, redirect:'error', signal:AbortSignal.timeout(30000),
      headers:{'content-type':'application/json',...headers}, body:JSON.stringify(body)
    });
    assert.equal(res.status, status, method+' '+path+' returned '+res.status);
    return res.json();
  }
  const base = 'cat-'+randomUUID(), index = base+'-idx', alias = base+'-alias', name = base+'-events';
  const stream = '/_data_stream/'+name, template = '/_index_template/'+name;
  const reference = (await call('/')).version.distribution === 'opensearch';
  const path = (target='') => '/_cat/count'+(target?'/'+target:'')+'?format=json';
  const globalCount = async () => BigInt((await call(path()+'&h=count'))[0].count);
  const initial = await globalCount();
  const isolation = 'Unexpected global count delta. Run on an isolated server without concurrent writes.';
  async function check(target, value) {
    const url = path(target), count = String(value);
    const message = target ? undefined : isolation;
    const rows = await call(url);
    assert.equal(rows.length, 1);
    const {epoch, timestamp} = rows[0];
    assert.match(epoch, /^\d+$/);
    assert.ok(Math.abs(Date.now()/1000 - Number(epoch)) < 60);
    assert.equal(timestamp, new Date(Number(epoch)*1000).toISOString().slice(11,19));
    assert.deepEqual(rows,[{epoch,timestamp,count}],message);
    assert.deepEqual(await call(url+'&ts=false'),[{count}],message);
    assert.deepEqual(await call(url+'&h=dc,docs.count,docsCount'),[{dc:count,'docs.count':count,docsCount:count}],message);
    const [times] = await call(url+'&h=t,time,hms,hhmmss,ts');
    assert.match(times.t,/^\d+$/);
    const utc = new Date(Number(times.t)*1000).toISOString().slice(11,19);
    assert.deepEqual(times,{t:times.t,time:times.t,hms:utc,hhmmss:utc,ts:utc});
  }
  assert.equal((await call(path(index),'GET',undefined,404)).error.type,'index_not_found_exception');
  await call('/'+index,'PUT',{mappings:{properties:{n:{type:'long'}}}});
  try {
    await check(index,0);
    await call('/'+index+'/_doc/1?refresh=true','PUT',{n:1},201);
    await call('/'+index+'/_doc/1?refresh=true','PUT',{n:2});
    await call('/'+index+'/_alias/'+alias,'PUT',{});
    try {
      await check(index,1);
      await check(alias,1);
      await check('',initial+1n);
      await call(template,'PUT',{index_patterns:[name+'*'],data_stream:{},template:{mappings:{properties:{'@timestamp':{type:'date'}}}}});
      try {
        await call(stream,'PUT');
        const guardHeaders = async () => reference ? {} : {
          'if-match':JSON.stringify((await call(stream)).data_streams[0].indices.at(-1).index_uuid)
        };
        try {
          const append = () => call('/'+name+'/_create/a?refresh=true','PUT',{'@timestamp':'2026-03-19T13:45:00Z'},201);
          await append();
          const guard = reference ? {} : {...await guardHeaders(),'x-rustsearch-stream-rollover':'true'};
          assert.equal((await call('/'+name+'/_rollover','POST',{},200,guard)).rolled_over,true);
          await append();
          await check(name,2);
          await check('',initial+3n);
        } finally {
          await call(stream,'DELETE',undefined,200,await guardHeaders());
        }
      } finally {
        await call(template,'DELETE');
      }
      await call('/'+index+'/_doc/1?refresh=true','DELETE');
      await check(alias,0);
      await check('',initial);
    } finally {
      await call('/'+index+'/_alias/'+alias,'DELETE');
    }
  } finally {
    await call('/'+index,'DELETE');
    assert.equal(await globalCount(),initial,'Global count changed from start to finish. Run on an isolated server without concurrent writes.');
  }
  console.log(port, 'CAT count passed for global, index, alias, two stream generations, updates, deletes, missing index and column aliases');
}
