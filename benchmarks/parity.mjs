// Contract subset only. Use disposable, single-node servers without credentials.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {request} from 'node:http';

assert.ok(process.argv.length > 2, 'Usage: node benchmarks/parity.mjs PORT [SECOND_PORT]');
for (const port of process.argv.slice(2)) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  const index = 'parity-' + randomUUID();
  const base = '/' + index;
  const call = (method, path, status, value) => new Promise((resolve, reject) => {
    const body = value ? JSON.stringify(value) : '';
    const req = request({hostname:'127.0.0.1', port, path, method, headers:{
      'Content-Type':'application/json','Content-Length':Buffer.byteLength(body)
    }}, res => {
      let text = '';
      res.setEncoding('utf8');
      res.on('data', chunk => text += chunk);
      res.on('error', reject);
      res.on('end', () => {
        try {
          assert.equal(res.statusCode, status, method+' '+path);
          resolve(text ? JSON.parse(text) : {});
        } catch (e) { reject(e); }
      });
    });
    req.on('error', reject);
    req.setTimeout(10000, () => req.destroy(new Error('request timeout')));
    req.end(body);
  });
  await call('HEAD','/',200);
  assert.ok((await call('GET','/',200)).version.number);
  assert.equal((await call('GET','/_cluster/health',200)).number_of_nodes,1);
  // Compare stable identity only. OpenSearch also reports paths and host data.
  async function singleDataNode(path) {
    const {_nodes, nodes} = await call('GET',path,200);
    assert.deepEqual(_nodes,{total:1,successful:1,failed:0});
    const ids = Object.keys(nodes);
    assert.equal(ids.length,1);
    const [id] = ids;
    const {name,version,roles} = nodes[id];
    for (const value of [id,name,version]) assert.ok(typeof value==='string' && value.length);
    assert.ok(Array.isArray(roles) && roles.includes('data'));
    return {id,name,version};
  }
  const all = await singleDataNode('/_nodes');
  const local = await singleDataNode('/_nodes/_local');
  assert.ok(all.id===local.id && all.name===local.name && all.version===local.version,
    'Local node identity differs from single-node inventory');
  const mappings = {properties:{code:{type:'keyword'}}};
  await call('PUT',base,200,{mappings});
  try {
    for (const suffix of ['', '/_mapping']) {
      assert.equal((await call('GET',base+suffix,200))[index].mappings.properties.code.type,'keyword');
    }
    await call('HEAD',base+'/_doc/a',404);
    await call('HEAD',base+'/_source/a',404);
    for (const [method,id] of [['PUT','a'],['POST','b']]) {
      const path = base+'/_create/'+id;
      assert.equal((await call(method,path,201,{code:id}))._id,id);
      await call(method,path,409,{code:'changed'});
      await call('HEAD',base+'/_doc/'+id,200);
      await call('HEAD',base+'/_source/'+id,200);
    }
    const auto = await call('POST',base+'/_doc',201,{code:'c'});
    assert.ok(auto._id);
    for (const method of ['POST','GET']) {
      const {_shards} = await call(method,base+'/_refresh',200);
      assert.equal(_shards.failed,0);
      assert.ok(_shards.successful > 0);
      assert.ok(_shards.total >= _shards.successful);
      assert.equal((await call('GET',base+'/_count',200)).count,3);
    }
    const multi = await call('GET',base+'/_mget',200,{ids:['b','missing','a']});
    assert.deepEqual(multi.docs.map(doc => doc._source?.code),['b',undefined,'a']);
    const hits = (await call('GET',base+'/_search',200,{query:{term:{code:'c'}}})).hits;
    assert.deepEqual(hits.hits.map(hit => hit._id),[auto._id]);
    assert.ok((await call('GET','/_cat/indices?format=json',200)).some(row => row.index===index));
    console.log(port, 'Discovery, mapping, create conflicts, auto IDs, exists, mget and search passed');
  } finally {
    await call('DELETE',base,200);
  }
}
