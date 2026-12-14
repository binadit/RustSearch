// Run on disposable loopback servers. Only compare rows belonging to the fixture.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {isDeepStrictEqual} from 'node:util';

// Do not include server metadata in assertion diagnostics.
function check(rows, expected) {
  assert.ok(isDeepStrictEqual(rows, expected), 'unexpected CAT alias rows');
}

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Usage: node benchmarks/cat-aliases.mjs PORT [SECOND_PORT]');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(+port <= 65535);
  async function call(path, method = 'GET', body) {
    const res = await fetch('http://127.0.0.1:' + port + path, {
      method, redirect:'error', signal:AbortSignal.timeout(30000),
      headers:{'content-type':'application/json'}, body:JSON.stringify(body)
    });
    assert.equal(res.status, 200, method+' '+path+' returned '+res.status);
    return res.json();
  }
  const id = 'cat-'+randomUUID(), index = id+'-index';
  const names = [id+'-plain',id+'-reader',id+'-writer'];
  const flags = ['-','false','true'];
  const url = name => '/_cat/aliases'+(name ? '/'+name : '')+'?format=json';
  const row = (alias,i) => ({alias,index,filter:'-','routing.index':'-','routing.search':'-',is_write_index:flags[i]});
  async function listing() {
    const rows = await call(url());
    return rows.filter(r => names.includes(r.alias)).sort((a,b) => a.alias.localeCompare(b.alias));
  }
  check(await listing(),[]);
  check(await call(url(names[0])),[]);
  await call('/'+index,'PUT',{mappings:{properties:{n:{type:'long'}}}});
  let added = false;
  try {
    const actions = names.map((alias,i) => ({add:{index,alias,...(i ? {is_write_index:i===2} : {})}}));
    await call('/_aliases','POST',{actions});
    added = true;
    check(await listing(),names.map(row));
    check(await call(url(index)),[]);
    for (const [i,alias] of names.entries()) {
      check(await call(url(alias)),[row(alias,i)]);
      const columns = 'a,idx,i,f,fi,ri,routingIndex,rs,routingSearch,w,isWriteIndex';
      check(await call(url(alias)+'&h='+columns),[{
        a:alias,idx:index,i:index,f:'-',fi:'-',ri:'-',routingIndex:'-',rs:'-',routingSearch:'-',
        w:flags[i],isWriteIndex:flags[i]
      }]);
    }
    const selected = (await call(url()+'&h=a,i,w')).filter(r => names.includes(r.a));
    check(selected.sort((a,b) => a.a.localeCompare(b.a)),names.map((a,i)=>({a,i:index,w:flags[i]})));
  } finally {
    if (added) {
      await call('/_aliases','POST',{actions:names.map(alias => ({remove:{index,alias}}))});
    }
    await call('/'+index,'DELETE');
  }
  check(await listing(),[]);
  check(await call(url(names[2])),[]);
  console.log(port, 'CAT aliases passed for global and named rows, all write settings, column aliases, missing and removed names');
}
