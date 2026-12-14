// Fixed UTC expectations. Use only disposable, unauthenticated loopback servers.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const docs = [
  {group:'a',at:['2024-02-28','2024-02-29',null,'2024-02-29','2024-04-01']},
  {group:'a',at:'2024-03-01T00:15:00+01:00'},
  {group:'a',at:null},
  {group:'b',at:'1969-12-31T23:59:59.999Z'},
  {group:'c',at:['2023-12-31','2024-01-01']},
  {group:'d',at:'2024-12-31T23:30:25.123Z'},
  {group:'a'}
];
const calendar = (calendar_interval, extra={})=>({calendar_interval,...extra});
const fixed = fixed_interval=>({fixed_interval});
const trials = [
  ['a',calendar('1M'),[['2024-02-01',2],['2024-03-01',0],['2024-04-01',1]]],
  ['a',calendar('day',{min_doc_count:2,time_zone:'UTC'}),[['2024-02-29',2]]],
  ['a',calendar('quarter'),[['2024-01-01',2],['2024-04-01',1]]],
  ['b',calendar('1w'),[['1969-12-29',1]]],
  ['b',fixed('15m'),[['1969-12-31T23:45:00Z',1]]],
  ['b',fixed('1ms'),[['1969-12-31T23:59:59.999Z',1]]],
  ['c',calendar('year',{time_zone:'+00:00'}),[['2023-01-01',1],['2024-01-01',1]]],
  ['c',calendar('week'),[['2023-12-25',1],['2024-01-01',1]]],
  ['c',fixed('1d'),[['2023-12-31',1],['2024-01-01',1]]],
  ['d',calendar('1m'),[['2024-12-31T23:30:00Z',1]]],
  ['d',calendar('1h'),[['2024-12-31T23:00:00Z',1]]],
  ['d',fixed('12h'),[['2024-12-31T12:00:00Z',1]]],
  ['d',fixed('10s'),[['2024-12-31T23:30:20Z',1]]],
  ['d',fixed('100ms'),[['2024-12-31T23:30:25.100Z',1]]],
  ['missing',calendar('1q'),[]]
];

async function probe(port) {
  assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);
  const base = 'http://127.0.0.1:' + port + '/histogram-' + randomUUID();
  async function call(method,path,body,status=200) {
    const bulk = typeof body === 'string';
    const response = await fetch(base + path, {
      method, redirect:'error', signal:AbortSignal.timeout(15000),
      headers:{'content-type':bulk ? 'application/x-ndjson' : 'application/json'},
      body:bulk ? body : JSON.stringify(body)
    });
    const data = await response.json();
    assert.equal(response.status,status,method + ' ' + path + ' ' + JSON.stringify(data).slice(0,200));
    return data;
  }
  await call('PUT','',{mappings:{properties:{
    group:{type:'keyword'}, at:{type:'date'}
  }}});
  try {
    const batch = docs.flatMap((source,i) => [{index:{_id:String(i)}},source]);
    const written = await call('POST','/_bulk?refresh=true',batch.map(x => JSON.stringify(x)).join('\n') + '\n');
    assert.equal(written.errors,false);
    for (const [i,[group,options,expected]] of trials.entries()) {
      const typed = i % 2 === 1;
      const result = await call('POST','/_search?typed_keys=' + typed,{
        from:1, size:typed ? 1 : 0, query:{term:{group}}, aggs:{bands:{date_histogram:{field:'at',...options}}}
      });
      const name = typed ? 'date_histogram#bands' : 'bands';
      assert.deepEqual(result.aggregations,{[name]:{
        buckets:expected.map(([date,doc_count]) => ({key:Date.parse(date),key_as_string:new Date(date).toISOString(),doc_count}))
      }},'trial ' + i);
    }
    console.log(port, trials.length, 'UTC date histograms passed');
  } finally {
    await call('DELETE','');
  }
}
assert.ok(process.argv.length >= 3, 'Usage: node benchmarks/date-histogram.mjs PORT [SECOND_PORT]');
for (const port of process.argv.slice(2)) await probe(port);
