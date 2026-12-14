// Exercise GET with a body as well as POST. Limit requests to loopback.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {request} from 'node:http';

const ports = process.argv.slice(2);
assert.ok(ports.length === 1 || ports.length === 2, 'Usage: node benchmarks/global-mget.mjs PORT [SECOND_PORT]');
for (const port of ports) {
  assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);
  const call = (method, path, body, expected = 200) => new Promise((resolve, reject) => {
    const data = body ? JSON.stringify(body) : '';
    const req = request({
      host:'127.0.0.1', port, path, method, signal:AbortSignal.timeout(15000),
      headers:{'content-type':'application/json','content-length':Buffer.byteLength(data)}
    }, response => {
      let text = '';
      response.setEncoding('utf8');
      response.on('error', reject);
      response.on('data', chunk => {
        text += chunk;
        if (text.length > 65536) response.destroy(new Error('oversize fixture response'));
      });
      response.on('end', () => {
        try {
          assert.equal(response.statusCode, expected, method + ' ' + path + ' ' + text.slice(0,200));
          resolve(JSON.parse(text));
        } catch (error) { reject(error); }
      });
    });
    req.on('error', reject);
    req.end(data);
  });
  const base = 'global-mget-' + randomUUID();
  const [blue, green, alias, missing] = ['blue','green','live','missing'].map(s => base + '-' + s);
  const created = [];
  let linked = false;
  try {
    for (const index of [blue, green]) {
      await call('PUT','/' + index,{mappings:{properties:{label:{type:'keyword'}}}});
      created.push(index);
      await call('PUT','/' + index + '/_doc/a?refresh=true',{label:index},201);
    }
    await call('POST','/_aliases',{actions:[{add:{index:blue, alias}}]});
    linked = true;
    const doc = (_index, _id = 'a') => ({_index, _id});
    const docs = [doc(alias), doc(green), doc(blue,'absent'), doc(missing), doc(alias)];
    for (const method of ['GET','POST']) {
      const result = (await call(method,'/_mget',{docs})).docs;
      assert.deepEqual(result.map(r => [r._index,r._id]), [
        [blue,'a'], [green,'a'], [blue,'absent'], [missing,'a'], [blue,'a']
      ]);
      for (const row of [result[0],result[1]]) {
        assert.equal(row.found,true);
        assert.equal(row._version,1);
        assert.deepEqual(row._source,{label:row._index});
      }
      assert.equal(result[2].found,false);
      assert.equal(result[2].error,undefined);
      assert.equal(result[3].found,undefined);
      assert.equal(result[3].error.type,'index_not_found_exception');
      assert.equal(result[3].error.index,missing);
      assert.deepEqual(result[4],result[0]);
    }
    console.log(port, 'GET/POST global multi-get passed, including alias and mixed misses');
  } finally {
    try {
      if (linked) await call('POST','/_aliases',{actions:[{remove:{index:blue, alias}}]});
    } finally {
      await Promise.all(created.map(index => call('DELETE','/' + index)));
    }
  }
}
