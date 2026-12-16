// Fixed UTC and local-offset expectations. Use only disposable, unauthenticated loopback servers.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const docs = [
  {group:'a',at:['2024-02-28','2024-02-29',null,'2024-02-29','2024-04-01']},
  {group:'a',at:'2024-03-01T00:15:00+01:00'},
  {group:'a',at:null},
  {group:'b',at:'1969-12-31T23:59:59.999Z'},
  {group:'c',at:['2023-12-31','2024-01-01']},
  {group:'d',at:'2024-12-31T23:30:25.123Z'},
  {group:'e',at:['1969-12-31T18:29:59.999Z','1969-12-31T18:30:00Z','1970-01-02T18:30:00Z']},
  {group:'f',at:['1970-01-01T03:29:59.999Z','1970-01-01T03:30:00Z']},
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
  ['missing',calendar('1q'),[]],
  ['b',calendar('week',{time_zone:'-03:30'}),[['1969-12-29T00:00:00.000-03:30',1]]],
  ['b',calendar('year',{time_zone:'+18:00'}),[['1970-01-01T00:00:00.000+18:00',1]]],
  ['b',calendar('day',{time_zone:'-18:00'}),[['1969-12-31T00:00:00.000-18:00',1]]],
  ['b',calendar('day',{time_zone:'-00:00'}),[['1969-12-31',1]]],
  ['b',{fixed_interval:'2h',time_zone:'+05:45'},[['1970-01-01T04:00:00.000+05:45',1]]],
  ['b',{fixed_interval:'2h',time_zone:'-03:30'},[['1969-12-31T20:00:00.000-03:30',1]]],
  ['d',calendar('year',{time_zone:'+00:30'}),[['2025-01-01T00:00:00.000+00:30',1]]],
  ['d',calendar('quarter',{time_zone:'+01:00'}),[['2025-01-01T00:00:00.000+01:00',1]]],
  ['a',calendar('month',{time_zone:'+01:00'}),[
    ['2024-02-01T00:00:00.000+01:00',1],['2024-03-01T00:00:00.000+01:00',1],['2024-04-01T00:00:00.000+01:00',1]
  ]],
  ['e',calendar('day',{time_zone:'+05:30'}),[
    ['1969-12-31T00:00:00.000+05:30',1],['1970-01-01T00:00:00.000+05:30',1],
    ['1970-01-02T00:00:00.000+05:30',0],['1970-01-03T00:00:00.000+05:30',1]
  ]],
  ['f',{fixed_interval:'1d',time_zone:'-03:30'},[
    ['1969-12-31T00:00:00.000-03:30',1],['1970-01-01T00:00:00.000-03:30',1]
  ]],
  ['missing',calendar('year',{time_zone:'-00:15'}),[]]
];

// Explicit expected midnights. No host timezone database is consulted.
for (const [group, time_zone, start, end, first, last, hours] of [
  ['ams-spring','Europe/Amsterdam','2024-03-31T00:00:00.000+01:00','2024-04-01T00:00:00.000+02:00',
    '2024-03-31T00:59:59Z','2024-03-31T01:00:00Z',23],
  ['ams-fall','Europe/Amsterdam','2024-10-27T00:00:00.000+02:00','2024-10-28T00:00:00.000+01:00',
    '2024-10-27T00:30:00Z','2024-10-27T01:30:00Z',25],
  ['Berlin-spring','Europe/Berlin','2024-03-31T00:00:00.000+01:00','2024-04-01T00:00:00.000+02:00',
    '2024-03-31T00:59:59Z','2024-03-31T01:00:00Z',23],
  ['Berlin-fall','Europe/Berlin','2024-10-27T00:00:00.000+02:00','2024-10-28T00:00:00.000+01:00',
    '2024-10-27T00:30:00Z','2024-10-27T01:30:00Z',25],
  ['Brussels-spring','Europe/Brussels','2024-03-31T00:00:00.000+01:00','2024-04-01T00:00:00.000+02:00',
    '2024-03-31T00:59:59Z','2024-03-31T01:00:00Z',23],
  ['Brussels-fall','Europe/Brussels','2024-10-27T00:00:00.000+02:00','2024-10-28T00:00:00.000+01:00',
    '2024-10-27T00:30:00Z','2024-10-27T01:30:00Z',25],
  ['lon-spring','Europe/London','2024-03-31T00:00:00.000Z','2024-04-01T00:00:00.000+01:00',
    '2024-03-31T00:59:59Z','2024-03-31T01:00:00Z',23],
  ['lon-fall','Europe/London','2024-10-27T00:00:00.000+01:00','2024-10-28T00:00:00.000Z',
    '2024-10-27T00:30:00Z','2024-10-27T01:30:00Z',25],
  ['ny-spring','America/New_York','2024-03-10T00:00:00.000-05:00','2024-03-11T00:00:00.000-04:00',
    '2024-03-10T06:59:59Z','2024-03-10T07:00:00Z',23],
  ['ny-fall','America/New_York','2024-11-03T00:00:00.000-04:00','2024-11-04T00:00:00.000-05:00',
    '2024-11-03T05:30:00Z','2024-11-03T06:30:00Z',25],
]) {
  assert.equal(Date.parse(end)-Date.parse(start),hours*3600000);
  docs.push({group,at:[first,last,null]},{group,at:start},
    {group,at:new Date(Date.parse(end)-1).toISOString()},{group,at:end});
  trials.push([group,calendar('day',{time_zone}),[[start,3],[end,1]]],
    [group,calendar('1d',{time_zone,min_doc_count:2}),[[start,3]]]);
}
docs.push({group:'gap',at:['2024-03-30','2024-04-01']});
trials.push(['gap',calendar('day',{time_zone:'Europe/Amsterdam'}),[
  ['2024-03-30T00:00:00.000+01:00',1],['2024-03-31T00:00:00.000+01:00',0],
  ['2024-04-01T00:00:00.000+02:00',1]
]]);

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
        from:1, size:typed ? 1 : 0, query:{term:{group}}, aggs:{
          bands:{date_histogram:{field:'at',...options}},
          total:{sum_bucket:{buckets_path:'bands>_count'}},
          low:{min_bucket:{buckets_path:'bands>_count'}},
          high:{max_bucket:{buckets_path:'bands>_count'}},
          stats:{stats_bucket:{buckets_path:'bands>_count'}},
          mean:{avg_bucket:{buckets_path:'bands>_count'}}
        }
      });
      const name = typed ? 'date_histogram#bands' : 'bands';
      const prefix = typed ? 'simple_value#' : '';
      const sum = expected.reduce((n,[,count]) => n+count,0);
      const counts=expected.map(([,count])=>count);
      const format=date=>/[+-]\d\d:\d\d$/.test(date) ? date : new Date(date).toISOString();
      const extreme=fn=>{
        const value=counts.length?fn(...counts):null;
        return {value,keys:expected.filter(([,n])=>n===value).map(([date])=>format(date))};
      };
      assert.deepEqual(result.aggregations,{
        [typed?'bucket_metric_value#low':'low']:extreme(Math.min),
        [typed?'bucket_metric_value#high':'high']:extreme(Math.max),
        [typed?'stats_bucket#stats':'stats']:{count:counts.length,sum,
          avg:counts.length?sum/counts.length:null,min:counts.length?Math.min(...counts):null,max:counts.length?Math.max(...counts):null},
        [prefix+'total']:{value:sum},
        [prefix+'mean']:{value:expected.length ? sum/expected.length : null},
        [name]:{
          buckets:expected.map(([date,doc_count]) => ({key:Date.parse(date),key_as_string:format(date),doc_count}))
        }
      },'trial ' + i);
    }
    for (const time_zone of ['+18:01','-18:01','+01:60']) {
      await call('POST','/_search',{aggs:{invalid:{date_histogram:{field:'at',calendar_interval:'year',time_zone}}}},400);
    }
    console.log(port, trials.length, 'date histograms with count pipelines and 3 invalid offsets passed');
  } finally {
    await call('DELETE','');
  }
}
assert.ok(process.argv.length >= 3, 'Usage: node benchmarks/date-histogram.mjs PORT [SECOND_PORT]');
for (const port of process.argv.slice(2)) await probe(port);
