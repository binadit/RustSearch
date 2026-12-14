// Run only against disposable loopback servers. No index or mapping setup.
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { setTimeout as delay } from 'node:timers/promises';

// Expected IDs are hand-labelled, independent of either query engine.
const trials = [
  {
    name: 'tickets',
    method: 'PUT',
    docs: {
      a: {subject:'Printer offline', open:true, priority:4, labels:['Urgent','Hardware','Hardware'], owner:{team:'IT West',floor:2}},
      b: {subject:'Printer storing', open:false, priority:5, labels:['Hardware'], owner:{team:'IT Oost'}},
      c: {subject:'Software offline', open:true, priority:2, labels:['Software'], owner:{team:'IT West',floor:2}}
    },
    facet: 'labels.keyword',
    values: doc => doc.labels,
    cases: [
      [{match_all:{}}, ['a','b','c']],
      [{match:{subject:'printer'}}, ['a','b']],
      [{term:{'subject.keyword':'Printer offline'}}, ['a']],
      [{term:{'subject.keyword':'printer offline'}}, []],
      [{match:{labels:'hardware'}}, ['a','b']],
      [{term:{'labels.keyword':'Urgent'}}, ['a']],
      [{match:{'owner.team':'west'}}, ['a','c']],
      [{term:{'owner.team.keyword':'IT Oost'}}, ['b']],
      [{bool:{filter:[{term:{open:true}},{range:{priority:{gte:4}}}]}}, ['a']]
    ]
  },
  {
    name: 'sensors',
    method: 'POST',
    docs: {
      x: {site:{region:{name:'Delta Noord'}}, online:true, reading:7.25, channels:[1,3]},
      y: {site:{region:{name:'Delta Zuid'}}, online:false, reading:7.75, channels:[1,2]},
      z: {site:{region:{name:'Delta Noord'}}, online:false, reading:8.25, channels:[2,3]}
    },
    facet: 'site.region.name.keyword',
    values: doc => [doc.site.region.name],
    cases: [
      [{match_all:{}}, ['x','y','z']],
      [{match:{'site.region.name':'noord'}}, ['x','z']],
      [{term:{'site.region.name.keyword':'Delta Zuid'}}, ['y']],
      [{term:{channels:3}}, ['x','z']],
      [{range:{reading:{gt:7.25,lt:8}}}, ['y']],
      [{bool:{filter:[{term:{online:false}},{term:{channels:3}}]}}, ['z']]
    ]
  }
];

async function run(port, {name, method, docs, facet, values, cases}) {
  const base = 'http://127.0.0.1:' + port + '/dynamic-' + name + '-' + randomUUID();
  async function request(verb, path, body) {
    const bulk = path === '/_bulk';
    const response = await fetch(base + path, {
      method:verb, redirect:'error', signal:AbortSignal.timeout(15000),
      headers:{'content-type':bulk ? 'application/x-ndjson' : 'application/json'},
      body:bulk ? body : JSON.stringify(body)
    });
    const result = await response.json();
    assert.ok(response.ok, verb + ' ' + path + ' ' + response.status + ' ' + JSON.stringify(result));
    return result;
  }

  let created = false;
  const ids = Object.keys(docs);
  try {
    if (method === 'PUT') {
      for (const id of ids) {
        const result = await request('PUT','/_doc/' + id,docs[id]);
        created = true;
        assert.equal(result.result,'created');
      }
    } else {
      const lines = ids.flatMap(id => [JSON.stringify({index:{_id:id}}),JSON.stringify(docs[id])]);
      const bulk = await request('POST','/_bulk',lines.join('\n') + '\n');
      created = true;
      assert.equal(bulk.errors,false,JSON.stringify(bulk.items));
      assert.deepEqual(bulk.items.map(item => item.index._id),ids);
    }

    for (const id of ids) {
      assert.deepEqual((await request('GET','/_doc/' + id))._source,docs[id]);
    }
    // Allow OpenSearch's periodic refresh to publish the documents.
    for (let n = 0; n < 30; n++) {
      if ((await request('POST','/_count',{query:{match_all:{}}})).count === ids.length) break;
      await delay(200);
    }
    for (const [query, expected] of cases) {
      const label = JSON.stringify(query);
      assert.equal((await request('POST','/_count',{query})).count,expected.length,label);
      const result = await request('POST','/_search',{query, aggs:{groups:{terms:{field:facet}}}});
      assert.equal(result.hits.total.value,expected.length,label);
      assert.deepEqual(result.hits.hits.map(hit => hit._id).sort(),expected,label);
      for (const hit of result.hits.hits) assert.deepEqual(hit._source,docs[hit._id],label);
      const counts = new Map();
      for (const id of expected) {
        for (const value of new Set(values(docs[id]))) counts.set(value,(counts.get(value) ?? 0) + 1);
      }
      const buckets = result.aggregations.groups.buckets;
      assert.equal(buckets.length,counts.size,label);
      assert.deepEqual(new Map(buckets.map(b => [b.key,b.doc_count])),counts,label);
    }
    if (name === 'tickets') {
      await request('POST','/_update/a',{doc:{owner:{floor:3},labels:['Updated']}});
      const updated = {...docs.a,owner:{team:'IT West',floor:3},labels:['Updated']};
      assert.deepEqual((await request('GET','/_doc/a'))._source,updated);
      assert.deepEqual(await request('GET','/_source/a'),updated);
      const batch = await request('POST','/_mget',{ids:['a','missing','a','b']});
      assert.deepEqual(batch.docs.map(d => [d._id,d.found,d._source]),[
        ['a',true,updated],['missing',false,undefined],['a',true,updated],['b',true,docs.b]
      ]);
    }
    console.log(port, name, method, cases.length, 'dynamic queries passed');
  } finally {
    if (created) await request('DELETE','');
  }
}

const ports = process.argv.slice(2);
assert.ok(ports.length,'Pass one or more local HTTP ports');
for (const port of ports) {
  assert.match(port,/^[0-9]+$/);
  for (const trial of trials) {
    try {
      await run(port,trial);
    } catch (error) {
      console.error(port,trial.name,error);
      process.exitCode = 1;
    }
  }
}
