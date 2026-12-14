// Run against disposable local instances. Every run creates its own index.
import { DatabaseSync } from 'node:sqlite';
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';

const variants = [];
for (const color of ['black', 'white', 'green']) {
  for (const size of [40, 41, 42, 43, 44]) {
    if (color === 'black' && size === 43) continue;
    for (const brand of ['Atlas', 'Delta', 'Nova']) {
      const n = variants.length;
      const digits = String(100 + (n * 17) % 101).padStart(12, '0');
      const checksum = [...digits].reduce((sum, digit, i) => sum + Number(digit) * (i % 2 ? 3 : 1), 0);
      variants.push({ name: brand + ' werkschoen', model: brand + (color === 'green' ? '-city' : '-trail'), stock: n % 4 !== 1, brand, color, size, price: 6000 + n * 117,
        ean: digits + (10 - checksum % 10) % 10 });
    }
  }
}
// A price sort must not accidentally pass when ordered by EAN instead.
assert.notDeepEqual(variants.map(v => v.ean), variants.map(v => v.ean).sort());
// A real variant regression requires a single model with black 42 and white 43.
const atlas = variants.filter(v => v.brand === 'Atlas');
const model = atlas.find(v => v.color === 'black' && v.size === 42).model;
assert.ok(atlas.some(v => v.model === model && v.color === 'white' && v.size === 43));
assert.ok(!atlas.some(v => v.model === model && v.color === 'black' && v.size === 43));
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
db.exec('CREATE TABLE variants (ean TEXT PRIMARY KEY, model TEXT, brand TEXT, color TEXT, size INTEGER, price INTEGER, stock INTEGER)');
const insert = db.prepare('INSERT INTO variants VALUES (?,?,?,?,?,?,?)');
for (const v of variants) insert.run(v.ean,v.model,v.brand,v.color,v.size,v.price,Number(v.stock));
// SQL and DSL specify the same ranges independently. Every boundary is an
// actual catalog price except for the deliberately empty final interval.
const checks = [];
for (const [bounds, sql, prices] of [
  [{gte:6000,lte:11000}, 'price BETWEEN ? AND ?', [6000,11000]],
  [{gte:6117,lte:6936}, 'price BETWEEN ? AND ?', [6117,6936]],
  [{gt:6117,lt:6936}, 'price > ? AND price < ?', [6117,6936]],
  [{gte:6117,lt:6936}, 'price >= ? AND price < ?', [6117,6936]],
  [{gt:6117,lte:6936}, 'price > ? AND price <= ?', [6117,6936]],
  [{gte:7989,lte:7989}, 'price = ?', [7989]],
  [{gt:7989}, 'price > ?', [7989]],
  [{lte:7989}, 'price <= ?', [7989]],
  [{gte:1,lte:2}, 'price BETWEEN ? AND ?', [1,2]]
]) {
  for (const stock of [false,true]) {
    const query = {bool:{filter:[{range:{price:bounds}},{term:{stock}}]}};
    for (const [sort,order,from,size] of [
      [{price:'desc'}, 'price DESC', 1, 3],
      [{price:'asc'}, 'price ASC', 0, 5],
      [{ean:'desc'}, 'ean DESC', 2, 4]
    ]) {
      checks.push({query, sql:sql + ' AND stock = ?', args:[...prices,Number(stock)], sort,order,from,size});
    }
  }
}
for (const [color,size] of [['black',42],['white',43],['black',43]]) {
  const query = {bool:{filter:[{term:{model}},{term:{color}},{term:{size}}]}};
  checks.push({query, sql:'model = ? AND color = ? AND size = ?', args:[model,color,size]});
}
// Combine all catalog constraints. Include a missing brand and both stock states.
for (const brand of ['Atlas','Delta','Nova','Absent']) {
  for (const stock of [false,true]) {
    const query = {bool:{filter:[{term:{brand}}, {term:{stock}},
      {range:{size:{gte:41,lte:43}}}, {range:{price:{gt:6200,lt:10400}}}]}};
    checks.push({query, sql:'brand = ? AND stock = ? AND size BETWEEN 41 AND 43 AND price > 6200 AND price < 10400',
      args:[brand,Number(stock)], sort:{price:'asc'}, order:'price ASC'});
  }
}
const code = variants[0].ean;
for (const value of [code, code.slice(1)]) {
  checks.push({query:{term:{ean:value}}, sql:'ean = ?', args:[value]});
  checks.push({query:{ids:{values:[value]}}, sql:'ean = ?', args:[value]});
}
checks.push({query:{match_all:{}}, sql:'1', args:[], size:0});

async function compareSql(request, {query, sql, args, sort={ean:'asc'}, order='ean ASC', from=0, size=10}) {
  const where = ' FROM variants WHERE ' + sql;
  const page = db.prepare('SELECT ean' + where + ' ORDER BY ' + order + ' LIMIT ? OFFSET ?');
  const groups = db.prepare('SELECT brand, COUNT(*) AS n, COUNT(DISTINCT model) AS models' + where + ' GROUP BY brand ORDER BY brand');
  const actual = await request('POST','/_search',{
    query, sort:[sort], from, size,
    aggs:{brands:{terms:{field:'brand'},aggs:{models:{cardinality:{field:'model'}}}}}
  });
  const expected = groups.all(...args);
  const label = JSON.stringify({query,sort,from,size});
  assert.equal(actual.hits.total.value,expected.reduce((n,row) => n + row.n, 0),label);
  assert.deepEqual(actual.hits.hits.map(h => h._id),page.all(...args,size,from).map(v => v.ean),label);
  const buckets = actual.aggregations.brands.buckets.map(b => [b.key,b.doc_count,b.models.value]);
  assert.deepEqual(buckets.sort(),expected.map(v => [v.brand,v.n,v.models]),label);
}

// Keep the relevance trial separate from price sorting and exact lookups.
const books = [
  ['0001','Astronomy','0000000000017'],
  ['0002','Study guide and worksheets for Astronomy','0000000000024'],
  ['0003','Protective cover for the Astronomy textbook','0000000000031'],
  ['0004','Ocean science','0000000000048']
];
async function compareBooks(request, port) {
  const lines = books.flatMap(([id,title,ean]) => [JSON.stringify({index:{_id:id}}),JSON.stringify({title,ean})]);
  assert.equal((await request('POST','/_bulk?refresh=true',lines.join('\n') + '\n')).errors,false);
  const ranked = await request('POST','/_search',{query:{match:{title:'astronomy'}}});
  assert.equal(ranked.hits.total.value,3);
  assert.equal(ranked.hits.hits[0]._id,'0001');
  assert.ok(ranked.hits.hits[0]._score > ranked.hits.hits[1]._score);
  for (const [query,ids] of [
    [{match_phrase:{title:'study guide'}},['0002']],
    [{term:{ean:'0000000000031'}},['0003']],
    [{ids:{values:['0001','0001','1']}},['0001']],
    [{ids:{values:['1']}},[]]
  ]) {
    const result = await request('POST','/_search',{query});
    assert.deepEqual(result.hits.hits.map(h => h._id),ids);
  }
  console.log(port, '5 book checks passed, including relevance without a sort and exact IDs');
}

const ports = process.argv.slice(2);
assert.ok(ports.length, 'Pass one or more local HTTP ports');
for (const port of ports) {
  assert.match(port, /^[1-9][0-9]{0,4}$/);
  assert.ok(Number(port)<=65535);
  for (const collection of ['catalog','books']) {
    const base = 'http://127.0.0.1:' + port + '/' + collection + '-' + randomUUID();
    async function request(method, path, body) {
      const bulk = typeof body === 'string';
      const response = await fetch(base + path, {method, redirect:'error', signal: AbortSignal.timeout(15000),
        headers:{'content-type':bulk ? 'application/x-ndjson' : 'application/json'},
        body:bulk ? body : JSON.stringify(body)});
      const result = await response.json();
      assert.ok(response.ok, JSON.stringify(result));
      return result;
    }
    const mapping = collection === 'catalog' ? properties : {title:{type:'text'},ean:{type:'keyword'}};
    await request('PUT','',{mappings:{properties:mapping}});
    try {
      if (collection === 'books') {
        await compareBooks(request, port);
        continue;
      }
      const lines = variants.flatMap(v => [JSON.stringify({index:{_id:v.ean}}),JSON.stringify(v)]);
      const bulk = await request('POST','/_bulk?refresh=true',lines.join('\n') + '\n');
      assert.equal(bulk.errors,false);
      for (const [query, expected] of cases) {
        const response = await request('POST','/_search',{query, size:50, sort:[{price:'asc'}],
          aggs:{brands:{terms:{field:'brand',size:10}}}});
        assert.equal(response.hits.total.value,expected.length);
        assert.deepEqual(response.hits.hits.map(hit => hit._id),expected.map(v => v.ean));
        const counts = Object.fromEntries(response.aggregations.brands.buckets.map(b => [b.key,b.doc_count]));
        const byBrand = Object.groupBy(expected,v => v.brand);
        assert.deepEqual(counts,Object.fromEntries(Object.entries(byBrand).map(([k,v]) => [k,v.length])));
      }
      for (const trial of checks) await compareSql(request, trial);
      // Run after the fixed variant counts so accessories cannot affect facets.
      const products = ['Runner X482','Spare laces for Runner X482','Replacement insole for Runner X482'];
      const ranking = products.flatMap((name,i) => [JSON.stringify({index:{_id:'runner-'+i}}), JSON.stringify({name})]);
      assert.equal((await request('POST','/_bulk?refresh=true',ranking.join('\n')+'\n')).errors,false);
      const ranked = await request('POST','/_search',{query:{match:{name:'X482'}}});
      assert.equal(ranked.hits.total.value,3);
      assert.equal(ranked.hits.hits[0]._id,'runner-0');
      assert.ok(ranked.hits.hits[0]._score > ranked.hits.hits[1]._score);
      console.log(port, 'Model outranks both accessories');
      console.log(port, checks.length, 'SQL checks passed');
      console.log(port, variants.length, 'variants,', cases.length, 'queries passed');
    } finally {
      await request('DELETE','');
    }
  }
}
db.close();
