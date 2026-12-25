// Run only against disposable loopback instances.
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';

const ports = process.argv.slice(2);
assert.ok(ports.length, 'usage: node benchmarks/field-mapping.mjs PORT [PORT ...]');
for (const port of ports) assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);
assert.equal(new Set(ports).size, ports.length);

const properties = {
  tag: {type:'keyword'}, name: {type:'text', fields:{keyword:{type:'keyword'}}},
  active: {type:'boolean'}, n: {type:'long'}, day: {type:'date'},
  obj: {properties:{age:{type:'long'}}},
  kids: {type:'nested', properties:{title:{type:'keyword'}}},
};
const leaves = {
  tag:properties.tag, name:properties.name, active:properties.active,
  n:properties.n, day:properties.day, 'name.keyword':properties.name.fields.keyword,
  'obj.age':properties.obj.properties.age, 'kids.title':properties.kids.properties.title,
};
const cases = ['tag','name','name.keyword','absent','absent,name,n','obj','obj.age',
  'kids','kids.title','tag,active,n,day','obj.age,kids.title,name.keyword'];
for (const port of ports) {
  const index = 'rs-field-' + randomUUID();
  const url = 'http://127.0.0.1:' + port + '/' + index;
  async function request(method, path = '', body) {
    const response = await fetch(url + path, {
      method, redirect:'error', signal:AbortSignal.timeout(15000),
      headers:{'content-type':'application/json'}, body:JSON.stringify(body),
    });
    assert.equal(response.status, 200, method + ' ' + path);
    return response.json();
  }
  await request('PUT', '', {mappings:{properties}});
  try {
    const response = await fetch('http://127.0.0.1:' + port + '/_mapping/field/name.keyword,absent', {redirect:'error', signal:AbortSignal.timeout(15000)});
    assert.equal(response.status, 200);
    assert.deepEqual((await response.json())[index], {mappings:{'name.keyword':{full_name:'name.keyword', mapping:{keyword:{type:'keyword'}}}}});
    for (const selector of cases) {
      const mappings = {};
      for (const field of selector.split(',')) {
        if (Object.hasOwn(leaves, field)) {
          mappings[field] = {full_name:field, mapping:{[field.split('.').at(-1)]:leaves[field]}};
        }
      }
      assert.deepEqual(await request('GET','/_mapping/field/' + selector), {[index]:{mappings}});
    }
  } finally {
    await request('DELETE');
  }
  console.log(port, cases.length + 1, 'field mapping cases passed');
}
