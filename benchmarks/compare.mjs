// Fixed, dependency-free workflow comparison. See docs/comparison.md.
import assert from 'node:assert/strict';
import {createHash, randomUUID} from 'node:crypto';
import {mkdir, mkdtemp, readFile, writeFile} from 'node:fs/promises';
import {request} from 'node:http';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';

function selfTest() {
  const row = {_id:'x',_source:{amount:4}};
  const response = {took:8,hits:{total:{value:1,relation:'eq'},hits:[row]}};
  assert.deepEqual(normalize('hits',response),[1,'eq',[['x',{amount:4}]]]);
  assert.deepEqual(diff(response,{...response,took:11}),[]);
  assert.equal(diff({a:null},{}).length,1);
  assert.equal(diff({_source:{took:1}},{_source:{took:2}})[0].path,'/_source/took');
  assert.equal(diff({a:[1,2]},{a:[2,1]}).length,2);
  assert.equal(diff({'a/b~':1},{'a/b~':2})[0].path,'/a~1b~0');
  assert.deepEqual(normalize('bulk',{errors:true,items:[
    {index:{_id:'b',status:400,error:{type:'mapper_parsing_exception'}}}
  ]}),[true,[['index','b',400,'mapper_parsing_exception']]]);
  assert.notDeepEqual(normalize('hits',response),[1,'eq',[['x',{amount:4,note:null}]]]);
  assert.throws(()=>validatePorts(['19263','19263']));
  assert.throws(()=>validatePorts(['http://example.invalid','1']));
  console.log('Comparison self-tests passed');
}

function validatePorts(ports) {
  assert.equal(ports.length, 2, 'Pass RustSearch and OpenSearch ports');
  for (const port of ports) {
    assert.match(port, /^[1-9][0-9]{0,4}$/);
    assert.ok(Number(port) <= 65535);
  }
  assert.notEqual(ports[0],ports[1], 'Use different servers');
}

// Keep missing paths distinct from null, including array holes and absent metadata.
function diff(left,right,path = '',out = []) {
  if (Object.is(left,right)) return out;
  if (left && right && typeof left === 'object' && typeof right === 'object'
      && Array.isArray(left) === Array.isArray(right)) {
    const keys = new Set([...Object.keys(left),...Object.keys(right)]);
    for (const key of keys) {
      if (!path && key === 'took' && typeof left.took === 'number' && typeof right.took === 'number') continue;
      const child = path + '/' + key.replaceAll('~','~0').replaceAll('/','~1');
      diff(Object.hasOwn(left,key) ? left[key] : undefined,
           Object.hasOwn(right,key) ? right[key] : undefined,child,out);
    }
  } else {
    out.push({path, left: left === undefined ? {absent:true} : left,
                    right: right === undefined ? {absent:true} : right});
  }
  return out;
}

function fixtures() {
  const mapping = {properties:{sku:{type:'keyword'},amount:{type:'long'},note:{type:'keyword'}}};
  const original = {sku:'001',amount:11,note:'old'};
  const replacement = {sku:'001',amount:25};
  const updated = {...replacement,amount:20};
  const a = {sku:'002',amount:10,note:'red'};
  const b = {sku:'003',amount:30};
  const batch = [
    {index:{_id:'a'}},a,
    {index:{_id:'bad'}},{amount:'invalid'},
    {index:{_id:'b'}},b,
    {create:{_id:'seed'}},{amount:100}
  ];
  const conflict = 'version_conflict_engine_exception';
  const bulkResult = (status,result) => [true,[
    ['index','a',status,result],['index','bad',400,'mapper_parsing_exception'],
    ['index','b',status,result],['create','seed',409,conflict]
  ]];
  const order = [['a',a],['seed',updated],['b',b]];
  const steps = [];
  function add(id,method,path,body,kind,status,expected) {
    const ndjson = Array.isArray(body);
    steps.push({id,method,path,kind,expected:[status,expected],
      contentType:ndjson ? 'application/x-ndjson' : 'application/json',
      body:ndjson ? body.map(item=>JSON.stringify(item)+'\n').join('') : body ? JSON.stringify(body) : ''});
  }
  add('create-index','PUT','',{mappings:mapping},'ack',200,true);
  add('mapping','GET','/_mapping',null,'mapping',200,mapping);
  add('missing','GET','/_doc/missing',null,'doc',404,['missing',false]);
  add('create','PUT','/_create/seed?refresh=true',original,'write',201,['seed','created']);
  add('conflict','POST','/_create/seed',{amount:200},'error',409,conflict);
  add('preserved','GET','/_doc/seed',null,'doc',200,['seed',true,original]);
  add('replace','PUT','/_doc/seed?refresh=true',replacement,'write',200,['seed','updated']);
  add('removed-field','GET','/_source/seed',null,'source',200,replacement);
  add('patch','POST','/_update/seed?refresh=true',{doc:{amount:20}},'write',200,['seed','updated']);
  add('partial','POST','/_bulk?refresh=true',batch,'bulk',200,bulkResult(201,'created'));
  add('retry','POST','/_bulk?refresh=true',batch,'bulk',200,bulkResult(200,'updated'));
  add('rejected','GET','/_doc/bad',null,'doc',404,['bad',false]);
  add('multiget','POST','/_mget',{ids:['b','bad','seed','a','b']},'docs',200,
    [['b',true,b],['bad',false],['seed',true,updated],['a',true,a],['b',true,b]]);
  add('ascending','POST','/_search',{sort:[{amount:'asc'}]},'hits',200,[3,'eq',order]);
  add('descending','POST','/_search',{sort:[{amount:'desc'}]},'hits',200,[3,'eq',[...order].reverse()]);
  add('missing-note','POST','/_search',{query:{term:{note:'red'}}},'hits',200,[1,'eq',[['a',a]]]);
  add('delete','DELETE','/_doc/seed?refresh=true',null,'write',200,['seed','deleted']);
  add('repeat-delete','DELETE','/_doc/seed',null,'write',404,['seed','not_found']);
  add('after-delete','GET','/_doc/seed',null,'doc',404,['seed',false]);
  add('remaining','GET','/_count',null,'count',200,2);
  return steps;
}

function normalize(kind,result,index) {
  const doc = d => Object.hasOwn(d,'_source') ? [d._id,d.found,d._source] : [d._id,d.found];
  switch (kind) {
    case 'ack': return result.acknowledged;
    case 'mapping': return result[index].mappings;
    case 'doc': return doc(result);
    case 'source': return result;
    case 'docs': return result.docs.map(doc);
    case 'write': return [result._id,result.result];
    case 'error': return result.error.type;
    case 'count': return result.count;
    case 'bulk': return [result.errors,result.items.map(row => {
      const [op] = Object.keys(row);
      const item = row[op];
      return [op,item._id,item.status,item.error?.type ?? item.result];
    })];
    case 'hits': return [result.hits.total.value,result.hits.total.relation,
      result.hits.hits.map(hit => [hit._id,hit._source])];
    default: throw new Error('Unknown fixture kind ' + kind);
  }
}

function call(port,method,path,body='',type='application/json') {
  return new Promise((resolve,reject) => {
    const req=request({
      host:'127.0.0.1',port:Number(port),method,path,agent:false,signal:AbortSignal.timeout(15000),
      headers:{'Content-Type':type,'Content-Length':Buffer.byteLength(body)}
    },async res=>{
      try {
        res.setEncoding('utf8');
        let text='';
        for await (const chunk of res) {
          text+=chunk;
          assert.ok(text.length<=2_097_152,'Unexpectedly large response');
        }
        resolve({status:res.statusCode,contentType:res.headers['content-type'],text});
      } catch (error) { reject(error); }
    });
    req.on('error',reject);
    req.end(body);
  });
}

async function main(args) {
  assert.ok(args.length===2 || args.length===3,'Usage: node benchmarks/compare.mjs RUST_PORT OPEN_PORT [NEW_DIRECTORY]');
  const ports=args.slice(0,2);
  validatePorts(ports);
  const dir=args[2] ? resolve(args[2]) : await mkdtemp(join(tmpdir(),'rustsearch-compare-'));
  if (args[2]) await mkdir(dir,{mode:0o700});
  console.log('Evidence:',dir);
  const save=(file,data)=>writeFile(join(dir,file+'.json'),JSON.stringify(data,null,2)+'\n',{mode:0o600});
  const index='compare-'+randomUUID();
  const steps=fixtures();
  const runnerSha256=createHash('sha256').update(await readFile(new URL(import.meta.url))).digest('hex');
  const manifest={started:new Date().toISOString(),node:process.version,runnerSha256,index,
    client:{host:'127.0.0.1',timeoutMs:15000,parallelism:1},servers:{}};
  const servers=['rustsearch','opensearch'];
  const records={rustsearch:{},opensearch:{}};
  await save('fixtures',steps);

  // Check both identities before writing to either server. No redirects or credentials.
  for (const [i,server] of servers.entries()) {
    const root=await call(ports[i],'GET','/');
    const info=JSON.parse(root.text);
    assert.equal(root.status,200);
    assert.ok(i===0 ? info.name==='RustSearch' : info.version?.distribution==='opensearch', 'Unexpected server at '+ports[i]);
    assert.ok(info.version.number);
    manifest.servers[server]={port:ports[i],version:info.version.number,root};
  }
  await save('manifest',manifest);
  for (const [i,server] of servers.entries()) {
    const port=ports[i], raw=records[server], meta=manifest.servers[server];
    let created=false;
    try {
      if (server==='opensearch') {
        meta.plugins=await call(port,'GET','/_nodes/plugins?filter_path=nodes.*.plugins.name,nodes.*.plugins.version');
      }
      for (const step of steps) {
        const res=await call(port,step.method,'/'+index+step.path,step.body,step.contentType);
        raw[step.id]=res;
        if (step.id==='create-index') {
          assert.equal(res.status,200,server+' index creation failed');
          created=true;
          meta.index=await call(port,'GET','/'+index);
          assert.equal(meta.index.status,200);
        }
      }
    } finally {
      try {
        if (created) {
          meta.cleanup=await call(port,'DELETE','/'+index);
          assert.equal(meta.cleanup.status,200,'Cleanup failed for '+index);
          assert.equal(JSON.parse(meta.cleanup.text).acknowledged,true);
        }
      } finally {
        await save(server,raw);
        await save('manifest',manifest);
      }
    }
  }
  const failures=[], normalized={}, differences={};
  let differenceCount=0;
  for (const {id,kind,expected} of steps) {
    const bodies={};
    const row=normalized[id]={expected};
    for (const server of servers) {
      const {status,text}=records[server][id];
      const data=bodies[server]=JSON.parse(text);
      try { row[server]=[status,normalize(kind,data,index)]; }
      catch (error) { row[server]=[status,{unexpectedShape:error.message}]; }
      const mismatch=diff(expected,row[server]);
      if (mismatch.length) failures.push({id,server,mismatch});
    }
    const fields=diff(bodies.rustsearch,bodies.opensearch);
    const status=diff(records.rustsearch[id].status,records.opensearch[id].status);
    if (fields.length || status.length) differences[id]={fields,status};
    differenceCount+=fields.length+status.length;
  }
  const summary={cases:steps.length,checks:steps.length*2,failed:failures.length,differences:differenceCount};
  await save('normalized',normalized);
  await save('differences',{summary,failures,differences});
  await save('manifest',{...manifest,finished:new Date().toISOString(),summary});
  console.log(summary);
  if (failures.length) {
    console.error(failures.map(f=>f.server+'/'+f.id).join(', '));
    process.exitCode=1;
  }
}

if (process.argv[2] === '--self-test') selfTest();
else await main(process.argv.slice(2));
