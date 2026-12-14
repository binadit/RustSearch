// Run against disposable local instances. Every run creates its own index.
import { DatabaseSync } from 'node:sqlite';
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { setTimeout as delay } from 'node:timers/promises';

const variants = [];
for (const color of ['black', 'white', 'green']) {
  for (const size of [40, 41, 42, 43, 44]) {
    if (color === 'black' && size === 43) continue;
    for (const brand of ['Atlas', 'Delta', 'Nova']) {
      const n = variants.length;
      const digits = String(n + 100).padStart(12, '0');
      const checksum = [...digits].reduce((sum, digit, i) => sum + Number(digit) * (i % 2 ? 3 : 1), 0);
      variants.push({ name: brand + ' werkschoen', model: brand + '-' + size, stock: n % 3 !== 1, brand, color, size, price: 6000 + n * 117,
        ean: digits + (10 - checksum % 10) % 10 });
    }
  }
}
const properties = Object.fromEntries(Object.entries({
  name: 'text', model: 'keyword', stock: 'boolean', brand: 'keyword', color: 'keyword', size: 'long', price: 'long', ean: 'keyword'
}).map(([field, type]) => [field, {type}]));
const cases = variants.map(item => [{term:{ean:item.ean}}, [item]]);
for (const color of ['black', 'white', 'green']) {
  for (const size of [40, 41, 42, 43, 44]) {
    cases.push([{bool:{filter:[{term:{color}}, {term:{size}}, {range:{price:{lt:9900}}}]}},
      variants.filter(v => v.color === color && v.size === size && v.price < 9900)]);
  }
}
cases.push([{match:{name:'werkschoen'}}, variants]);
for (const brand of ['Atlas', 'Delta', 'Nova']) {
  cases.push([{match:{name:brand}}, variants.filter(v => v.brand === brand)]);
}
const db = new DatabaseSync(':memory:');
db.exec('CREATE TABLE variants (ean TEXT PRIMARY KEY, model TEXT, brand TEXT, size INTEGER, price INTEGER, stock INTEGER)');
const insert = db.prepare('INSERT INTO variants VALUES (?,?,?,?,?,?)');
for (const v of variants) insert.run(v.ean,v.model,v.brand,v.size,v.price,Number(v.stock));
const where = ' FROM variants WHERE price BETWEEN ? AND ? AND stock = ?';
const page = db.prepare('SELECT ean' + where + ' ORDER BY price DESC LIMIT 3 OFFSET 1');
const groups = db.prepare('SELECT brand, COUNT(*) AS n, COUNT(DISTINCT model) AS models' + where + ' GROUP BY brand ORDER BY brand');
const ports = process.argv.slice(2);
assert.ok(ports.length, 'Pass one or more local HTTP ports');
for (const port of ports) {
  assert.match(port, /^[0-9]+$/);
  const base = 'http://127.0.0.1:' + port + '/catalog-' + randomUUID();
  async function request(method, path, body) {
    const bulk = typeof body === 'string';
    const response = await fetch(base + path, {method, signal: AbortSignal.timeout(15000),
      headers:{'content-type':bulk ? 'application/x-ndjson' : 'application/json'},
      body:bulk ? body : JSON.stringify(body)});
    const result = await response.json();
    assert.ok(response.ok, JSON.stringify(result));
    return result;
  }
  await request('PUT','',{mappings:{properties}});
  try {
    const lines = variants.flatMap(v => [JSON.stringify({index:{_id:v.ean}}),JSON.stringify(v)]);
    const bulk = await request('POST','/_bulk',lines.join('\n') + '\n');
    assert.equal(bulk.errors,false);
    for (let attempt = 0; attempt < 30; attempt++) {
      if ((await request('POST','/_count',{query:{match_all:{}}})).count === variants.length) break;
      await delay(200);
    }
    for (const [query, expected] of cases) {
      const response = await request('POST','/_search',{query, size:50, sort:[{price:'asc'}],
        aggs:{brands:{terms:{field:'brand',size:10}}}});
      assert.equal(response.hits.total.value,expected.length);
      assert.deepEqual(response.hits.hits.map(hit => hit._id),expected.map(v => v.ean));
      const counts = Object.fromEntries(response.aggregations.brands.buckets.map(b => [b.key,b.doc_count]));
      const byBrand = Object.groupBy(expected,v => v.brand);
      assert.deepEqual(counts,Object.fromEntries(Object.entries(byBrand).map(([k,v]) => [k,v.length])));
    }
    for (const [gte,lte] of [[6000,11000],[6117,6936],[7989,7989],[1,2]]) {
      for (const stock of [false,true]) {
        const args = [gte,lte,Number(stock)];
        const actual = await request('POST','/_search',{
          query:{bool:{filter:[{range:{price:{gte,lte}}},{term:{stock}}]}},
          sort:[{price:'desc'}], from:1, size:3,
          aggs:{brands:{terms:{field:'brand'},aggs:{models:{cardinality:{field:'model'}}}}}
        });
        assert.deepEqual(actual.hits.hits.map(h => h._id),page.all(...args).map(v => v.ean));
        const buckets = actual.aggregations.brands.buckets.map(b => [b.key,b.doc_count,b.models.value]);
        assert.deepEqual(buckets.sort(),groups.all(...args).map(v => [v.brand,v.n,v.models]));
      }
    }
    console.log(port, '8 SQL checks passed');
    console.log(port, variants.length, 'variants,', cases.length, 'queries passed');
  } finally {
    await request('DELETE','');
  }
}
db.close();
