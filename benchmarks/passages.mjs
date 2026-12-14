// Exercise the embedded host's public fixture through a real authenticated HTTP process.
import assert from 'node:assert/strict';
import {spawn,execFile} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {mkdtemp,readFile,rm,writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {promisify} from 'node:util';
import {fileURLToPath} from 'node:url';
import {resolve} from 'node:path';
import {createInterface} from 'node:readline';

// Do not send temporary credentials through an environment-configured proxy.
if (process.env.NODE_USE_ENV_PROXY === '1' || process.execArgv.includes('--use-env-proxy')
    || process.env.NODE_OPTIONS?.includes('--use-env-proxy')) {
  throw new Error('Disable the Node environment proxy for this loopback probe');
}
const fixture = await readFile(new URL('./embedded/passages.txt',import.meta.url),'utf8');
const rows = fixture.trimEnd().split('\n').map((line,position) => {
  const [ruling,section,tenant,access,start,end,court,areas,year,text] = line.split('|');
  return {
    index:tenant+'-'+access, id:ruling+'-'+section,
    source:{ruling,section,start:+start,end:+end,court,area:areas.split(','),year,text,position}
  };
});
const visible = rows.filter(r => r.index === 'demo-public');
assert.equal(visible.length,8);
const facets = ['court','area','year'];
const admin = randomBytes(32).toString('hex');
const reader = randomBytes(32).toString('hex');
const binary = resolve(process.env.CARGO_TARGET_DIR || 'target','debug/rustsearch');
const dir = await mkdtemp(resolve(tmpdir(),'rustsearch-passages-'));

// Independent reference keyed by stable passage ID or ruling ID, never by hit count alone.
function buckets(matches,field,grouped) {
  const groups = new Map();
  for (const {id,source} of matches) {
    for (const key of [source[field]].flat()) {
      if (!groups.has(key)) groups.set(key,{passages:new Set(),rulings:new Set()});
      groups.get(key).passages.add(id);
      groups.get(key).rulings.add(source.ruling);
    }
  }
  return [...groups].map(([key,{passages,rulings}]) => grouped
    ? {key,doc_count:rulings.size}
    : {key,doc_count:passages.size,rulings:{value:rulings.size}})
    .sort((a,b) => b.doc_count-a.doc_count || (a.key < b.key ? -1 : 1));
}

async function seed(call) {
  const properties = {};
  for (const field of ['ruling','section',...facets]) properties[field] = {type:'keyword'};
  for (const field of ['start','end','position']) properties[field] = {type:'long'};
  properties.text = {type:'text'};
  for (const index of new Set(rows.map(r => r.index))) {
    await call(admin,'PUT','/'+index,{mappings:{properties}});
  }
  for (const {index,id,source} of rows) await call(admin,'PUT','/'+index+'/_doc/'+id,source,201);
}

async function groupCounts(port,years) {
  const bridge=fileURLToPath(new URL('../tools/mcp.mjs',import.meta.url));
  const rpc=(id,method,params)=>JSON.stringify({jsonrpc:'2.0',id,method,params});
  const input=[
    rpc(0,'initialize',{clientInfo:{name:'passages',version:'1'},capabilities:{},protocolVersion:'2025-11-25'}),
    rpc(undefined,'notifications/initialized'),
    ...years.map((year,i)=>rpc(i+1,'tools/call',{name:'rustsearch_group_counts',arguments:{
      field:'text',text:'harbor',buckets:facets,distinct_by:'ruling',
      validity:{start:'start',end:'end',at:year}
    }}))
  ].join('\n')+'\n';
  const run=promisify(execFile)(process.execPath,[bridge,'--port',port,'--index','demo-public',
    '--key-file',dir+'/reader'],{timeout:30000});
  run.child.stdin.on('error',()=>{});
  run.child.stdin.end(input);
  const {stdout,stderr}=await run;
  assert.equal(stderr,'');
  assert.ok(!stdout.includes(reader));
  const replies=stdout.trimEnd().split('\n').map(line=>JSON.parse(line));
  assert.equal(replies.length,years.length+1);
  return replies.slice(1).map(({result,error,id},i)=>{
    assert.equal(id,i+1);
    assert.equal(error,undefined);
    assert.ok(!result.isError);
    return JSON.parse(result.content[0].text);
  });
}

async function check(call,port) {
  const path = '/demo-public/_search';
  await call(null,'POST',path,{},401);
  await call(reader,'DELETE','/demo-public/_doc/A-1',undefined,403);
  await call(reader,'POST','/_mget',{docs:[{_index:'other-public',_id:'A-4'}]},403);
  for (const {index,id,source} of rows.filter(r => r.index !== 'demo-public')) {
    const direct = '/'+index+'/_source/'+id;
    assert.deepEqual(await call(admin,'GET',direct),source);
    await call(reader,'GET',direct,undefined,403);
    await call(reader,'POST','/'+index+'/_search',{},403);
    await call(reader,'GET','/demo-public/_source/'+id,undefined,404);
  }
  const unfiltered = await call(reader,'POST',path,{sort:{position:'asc'}});
  assert.deepEqual(unfiltered.hits.hits.map(h => h._id),visible.map(r => r.id));
  const scenarios = [
    [2024,['A-1','A-2','A-3','C-1','E-1']],
    [2025,['A-1','A-2','A-3','B-1','C-1']],
    [2026,['A-1','A-2','A-3','B-1','C-1','F-1']],
    [2030,[]]
  ];
  const answers=await groupCounts(port,scenarios.map(([year])=>year));
  for (const [i,[year,ids]] of scenarios.entries()) {
    const matches = visible.filter(({source:s}) =>
      s.start <= year && year < s.end && s.text.split(' ').includes('harbor'));
    assert.deepEqual(matches.map(r => r.id),ids);
    const query = {bool:{must:{match:{text:'harbor'}},filter:[
      {range:{start:{lte:year}}},{range:{end:{gt:year}}}
    ]}};
    for (const grouped of [false,true]) {
      const aggs = {};
      for (const field of facets) {
        aggs[field] = {terms:{field,size:10}};
        if (!grouped) aggs[field].aggs = {rulings:{cardinality:{field:'ruling'}}};
      }
      for (const [from,size] of [[0,2],[2,2],[4,2],[6,2],[0,0]]) {
        const request = {query,aggs,from,size,sort:{position:'asc'}};
        if (grouped) request.distinct_by = 'ruling';
        const {hits,aggregations} = await call(reader,'POST',path,request);
        assert.equal(hits.total.value,ids.length);
        if (!grouped && size===0) {
          const groups=facets.map(field=>({
            field,sum_other_doc_count:aggregations[field].sum_other_doc_count,
            buckets:aggregations[field].buckets.map(b=>({
              key:b.key,doc_count:b.doc_count,distinct_count:b.rulings.value
            }))
          }));
          assert.deepEqual(answers[i],{scope:'whole_result',matched_rows:ids.length,groups});
        }
        const page = matches.slice(from,from+size);
        assert.deepEqual(hits.hits.map(h => [h._id,h._source]),page.map(r => [r.id,r.source]));
        for (const field of facets) {
          assert.deepEqual(aggregations[field].buckets,buckets(matches,field,grouped));
          assert.equal(aggregations[field].sum_other_doc_count,0);
        }
      }
    }
  }
}

async function run(initial) {
  const child = spawn(binary,['--data',dir+'/db','--bind','127.0.0.1:0','--auth-file',dir+'/auth'],
    {stdio:['ignore','pipe','inherit']});
  const stopped = new Promise(done => child.once('close',done));
  const lines = createInterface({input:child.stdout});
  let completed = false;
  try {
    const first = await new Promise((ok,fail) => {
      const timer = setTimeout(() => fail(new Error('startup timed out')),10000).unref();
      child.once('error',fail);
      lines.once('line',line => {clearTimeout(timer);ok(line);});
      lines.once('close',() => fail(new Error('missing server address')));
    });
    const base = first.match(/^RustSearch listening on (http:\/\/127\.0\.0\.1:\d+)$/)?.[1];
    assert.ok(base);
    async function call(token,method,path,body,status=200) {
      const headers = {'content-type':'application/json'};
      if (token) headers.authorization = 'Bearer '+token;
      const response = await fetch(base+path,{
        method,headers,body:JSON.stringify(body),redirect:'error',signal:AbortSignal.timeout(10000)
      });
      const text = await response.text();
      assert.equal(response.status,status,method+' '+path+' returned '+response.status);
      if (status < 400) return JSON.parse(text);
    }
    if (initial) await seed(call);
    await check(call,new URL(base).port);
    completed = true;
  } finally {
    child.kill('SIGINT');
    const timer = setTimeout(() => child.kill('SIGKILL'),5000).unref();
    const status = await stopped;
    clearTimeout(timer);
    if (completed) assert.equal(status,0,'server shutdown failed');
  }
}

try {
  await writeFile(dir+'/auth',admin+' admin\n'+reader+' read:demo-public\n',{mode:0o600});
  await writeFile(dir+'/reader',reader+' read:demo-public\n',{mode:0o600});
  await run(true);
  await run(false);
  console.log('Passage REST and MCP probe passed before and after restart: 80 REST and 8 MCP searches plus access checks.');
} finally {
  await rm(dir,{recursive:true,force:true});
}
