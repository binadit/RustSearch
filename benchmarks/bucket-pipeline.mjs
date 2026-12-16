// Fixed expectations for pipeline metrics over numeric histogram counts.
import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';

const docs = [
  {group:'a', cents:[-21,-20,-20,null,-11,0,9,30], reading:[-2.5,-1.25,1.25]},
  {group:'a', cents:[-11,10,31], reading:[-1.251,-1.25,-1.249,1.25]},
  {group:'a', cents:null, reading:[]},
  {group:'b', cents:500, reading:50}
];
const cents = {field:'cents', interval:10};
const group = {term:{group:'a'}};
const none = {term:{group:'missing'}};
const trials = [
  ...[[1e7,'1.0E7'],[1e-4,'1.0E-4']].map(([interval,label]) => {
    const ties = [0,['-' + label,'0.0',label]];
    return [none,{...cents,interval,extended_bounds:{min:-interval,max:interval}},0,0,ties,ties];
  }),
  [group,cents,7,1,[0,['-10.0','20.0']],[2,['-20.0','30.0']]],
  [group,{...cents,min_doc_count:1},7,1.4,[1,['-30.0','0.0','10.0']],[2,['-20.0','30.0']]],
  [group,{...cents,min_doc_count:2},4,2,[2,['-20.0','30.0']],[2,['-20.0','30.0']]],
  [none,cents,0,null,[null,[]],[null,[]]],
  [none,{...cents,extended_bounds:{min:-1,max:10}},0,0,[0,['-10.0','0.0','10.0']],[0,['-10.0','0.0','10.0']]],
  [group,{field:'reading',interval:1.25},6,1.5,[0,['0.0']],[2,['-2.5','-1.25','1.25']]]
];
async function probe(port) {
  assert.ok(/^[1-9]\d{0,4}$/.test(port) && Number(port) <= 65535);
  const base = 'http://127.0.0.1:' + port + '/bucket-pipeline-' + randomUUID();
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
    group:{type:'keyword'}, cents:{type:'long'}, reading:{type:'double'}
  }}});
  try {
    const batch = docs.flatMap((source,i) => [{index:{_id:String(i)}},source]);
    const written = await call('POST','/_bulk?refresh=true',batch.map(x => JSON.stringify(x)).join('\n') + '\n');
    assert.equal(written.errors,false);
    for (const [query,histogram,sum,avg,min,max] of trials) {
      const aggs = {bands:{histogram}};
      for (const kind of ['sum','avg','max','min','stats']) aggs[kind] = {[kind+'_bucket']:{buckets_path:'bands>_count'}};
      for (const typed of [false,true]) {
        const response = await call('POST','/_search?typed_keys=' + typed,{size:1,from:1,query,aggs});
        const values = response.aggregations;
        const scalar = typed ? 'simple_value#' : '';
        const extrema = typed ? 'bucket_metric_value#' : '';
        const buckets=values[typed?'histogram#bands':'bands'].buckets;
        assert.deepEqual(values[typed?'stats_bucket#stats':'stats'],{
          count:buckets.length,min:min[0],max:max[0],avg,sum
        });
        assert.deepEqual(values[scalar+'sum'],{value:sum});
        assert.deepEqual(values[scalar+'avg'],{value:avg});
        assert.deepEqual(values[extrema+'min'],{value:min[0],keys:min[1]});
        assert.deepEqual(values[extrema+'max'],{value:max[0],keys:max[1]});
      }
    }
    const series = [
      [group,cents,[1,2,0,1,1,0,2]],
      [none,cents,[]],
      [none,{...cents,min_doc_count:0,extended_bounds:{min:-1,max:10}},[0,0,0]],
      [group,{field:'reading',interval:1.25},[2,2,0,2]]
    ];
    const aggregations = {
      running:{cumulative_sum:{buckets_path:'_count'}},
      difference:{derivative:{buckets_path:'_count'}}
    };
    for (const [query,histogram,counts] of series) {
      const aggs = {bands:{histogram,aggregations}};
      for (const typed of [false,true]) {
        const response = await call('POST','/_search?typed_keys=' + typed,{size:1,from:1,query,aggs});
        const rows = response.aggregations[typed ? 'histogram#bands' : 'bands'].buckets;
        assert.deepEqual(rows.map(row => row.doc_count),counts);
        for (const [i,row] of rows.entries()) {
          const total = counts.slice(0,i+1).reduce((a,b) => a+b,0);
          assert.deepEqual(row[typed ? 'simple_value#running' : 'running'],{value:total});
          assert.deepEqual(row[typed ? 'derivative#difference' : 'difference'],
            i === 0 ? undefined : {value:counts[i]-counts[i-1]});
        }
      }
    }
    const bands = {histogram:{...cents,min_doc_count:1},aggregations};
    await call('POST','/_search',{size:0,aggs:{bands}},400);
    console.log(port, (trials.length + series.length) * 2 + 1, 'histogram pipeline checks passed');
  } finally {
    await call('DELETE','');
  }
}
assert.ok(process.argv.length >= 3, 'Usage: node benchmarks/bucket-pipeline.mjs PORT [SECOND_PORT]');
for (const port of process.argv.slice(2)) await probe(port);
