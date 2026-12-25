// Unix. Restore one real snapshot, then bring the copy forward to later
// ones with tools/advance-rs2.mjs. Starts only its own children on fresh
// loopback data with synthetic documents.
import assert from 'node:assert/strict';
import {spawn,spawnSync} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {copyFileSync,mkdirSync,mkdtempSync,readFileSync,realpathSync,rmSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';
import {fileURLToPath} from 'node:url';
import {crc32} from 'node:zlib';

const [binary,...extra]=process.argv.slice(2);
assert.ok(binary && !extra.length && process.platform!=='win32','Usage: node benchmarks/advance-rs2.mjs BINARY (Unix only)');
const tool=fileURLToPath(new URL('../tools/advance-rs2.mjs',import.meta.url));
process.umask(0o077);
const work=mkdtempSync(join(realpathSync(tmpdir()),'rustsearch-advance-'));
const children=new Set(), feed=join(work,'feed'), auth=join(work,'auth'), token=randomBytes(32).toString('hex');
mkdirSync(feed);
writeFileSync(auth,token+' admin\n',{mode:0o600});
process.on('exit',()=>{
  for (const child of children) child.kill('SIGKILL');
  rmSync(work,{recursive:true,force:true});
});
for (const signal of ['SIGINT','SIGTERM','SIGHUP']) process.once(signal,()=>process.exit(1));

async function start(...args) {
  const child=spawn(resolve(binary),[...args,'--bind','127.0.0.1:0','--auth-file',auth],{stdio:['ignore','pipe','inherit']});
  children.add(child);
  const closed=new Promise(done=>child.once('close',()=>{ children.delete(child); done(); }));
  const lines=createInterface({input:child.stdout});
  const line=await Promise.race([lines[Symbol.asyncIterator]().next().then(row=>row.value),delay(60000,undefined,{ref:false})]);
  lines.close();
  const port=/^RustSearch listening on http:\/\/127\.0\.0\.1:(\d+)$/.exec(line??'')?.[1];
  assert.ok(port,'server did not start');
  const text=async(method,path,body,expected=[200,201])=>{
    const raw=typeof body==='string';
    const reply=await fetch(`http://127.0.0.1:${port}${path}`,{method,body:body===undefined||raw?body:JSON.stringify(body),
      redirect:'error',signal:AbortSignal.timeout(60000),
      headers:{authorization:'Bearer '+token,'content-type':path.endsWith('_bulk')?'application/x-ndjson':'application/json'}});
    const answer=await reply.text();
    assert.ok(expected.includes(reply.status),`${method} ${path}: ${reply.status} ${answer.slice(0,300)}`);
    return answer;
  };
  return {port,text,call:async(...args)=>JSON.parse(await text(...args)),stop:()=>{ child.kill('SIGINT'); return closed; }};
}
const bulk=async(node,index,rows)=>{
  const reply=await node.call('POST',`/${index}/_bulk`,rows.map(row=>JSON.stringify(row)+'\n').join(''));
  assert.equal(reply.errors,false,JSON.stringify(reply).slice(0,300));
};
function advance(node,from,to,code,apply=true,env={}) {
  const run=spawnSync(process.execPath,[tool,from,to,String(node.port),...(apply?['--apply']:[])],
    {encoding:'utf8',timeout:300000,env:{...process.env,RUSTSEARCH_TOKEN:token,...env}});
  assert.equal(run.status,code,run.stdout+run.stderr);
  // Documents, IDs and the token stay out of every message.
  assert.ok(!/PRIVATE|item-|sl\/ash/.test(run.stdout+run.stderr) && !(run.stdout+run.stderr).includes(token));
  if (code) assert.equal(run.stdout,'');
  return code?run.stderr:JSON.parse(run.stdout);
}
// Raw text of every document, so that no number is rounded here either.
async function contents(node,index,ids) {
  const found=[];
  for (let at=0;at<ids.length;at+=200) {
    found.push(...(await node.text('POST',`/${index}/_mget`,{ids:ids.slice(at,at+200)})).replace(/"_(seq_no|primary_term)":\d+,?/g,'').split('{"_id"').slice(1)
      .map(row=>row.replace(/[\],}]+$/,'')));
  }
  return found;
}
const deadline=Date.now()+600000;
let captured=0;
async function capture(writer,seen) {
  // The published file follows the last write within a second or so.
  for (;;) {
    const raw=readFileSync(join(feed,'current.rsnap'),'utf8');
    if (seen(raw)) {
      const file=join(work,`snapshot-${captured++}.rsnap`);
      writeFileSync(file,raw);
      return file;
    }
    assert.ok(Date.now()<deadline,'the snapshot did not appear');
    await delay(200);
  }
}
// The same rows with another tail or body, and a correct checksum.
function forge(file,change) {
  const rows=change(readFileSync(file,'utf8').trimEnd().split('\n').slice(0,-1)).join('\n')+'\n';
  const target=join(work,`forged-${captured++}.rsnap`);
  writeFileSync(target,rows+crc32(rows)+'\n');
  return target;
}

const COUNT=3000, ODD=['with space','sl/ash','caf\u00e9 \u20ac','q"uote\\','grin-\u{1f600}'];
const item=n=>({title:`PRIVATE item ${n}`,units:n,price:n/8,tags:[`t${n%5}`],place:{shelf:n%40}});
const mappings={properties:{title:{type:'text',fields:{keyword:{type:'keyword'}}},units:{type:'long'},price:{type:'double'},tags:{type:'keyword'},
  place:{properties:{shelf:{type:'long'}}},body:{type:'text',analyzer:'rs_fold_v1'},variants:{type:'nested',properties:{sku:{type:'keyword'}}},point:{type:'knn_vector',dimension:2}}};
const writer=await start('--data',join(work,'origin'),'--publish',feed);
await writer.call('PUT','/items',{mappings});
await writer.call('PUT','/quiet',{mappings:{properties:{n:{type:'long'}}}});
await bulk(writer,'quiet',[{index:{_id:'only'}},{n:1}]);
for (let at=0;at<COUNT;at+=500) {
  await bulk(writer,'items',Array.from({length:500},(_,i)=>[{index:{_id:`item-${at+i}`}},item(at+i)]).flat());
}
for (const [n,id] of ODD.entries()) await writer.call('PUT',`/items/_doc/${encodeURIComponent(id)}`,item(n));
await writer.text('PUT','/items/_doc/edge','{"units":-9223372036854775808,"price":0.1}');
await writer.call('PUT','/items/_doc/marker-1',item(1));
const first=await capture(writer,raw=>raw.includes('"marker-1"'));

// Changes of every kind, one new field and one new index.
await bulk(writer,'items',Array.from({length:40},(_,i)=>[{index:{_id:`item-${i*7}`}},{...item(i),body:'PRIVATE Caf\u00e9'}]).flat());
await bulk(writer,'items',Array.from({length:25},(_,i)=>({delete:{_id:`item-${i*7+1}`}})));
await bulk(writer,'items',Array.from({length:30},(_,i)=>[{index:{_id:`item-late-${i}`}},{...item(i),variants:[{sku:'a'}],point:[0.5,1]}]).flat());
for (const id of ODD) await writer.call('POST',`/items/_update/${encodeURIComponent(id)}`,{doc:{units:77}});
await writer.text('PUT','/items/_doc/edge','{"units":9223372036854775807,"price":1e300}');
await writer.call('DELETE','/items/_doc/item-500');
await writer.call('PUT','/items/_doc/item-500',item(1));
await writer.call('PUT','/items/_doc/item-501?version=9007199254740993&version_type=external',item(2));
await writer.call('PUT','/items/_mapping',{properties:{stock:{type:'long'},seen:{properties:{at:{type:'date'}}}}});
await writer.call('PUT','/items/_doc/item-502',{stock:4,seen:{at:'2026-12-25T00:00:00Z'}});
await writer.call('PUT','/fresh',{mappings});
await bulk(writer,'fresh',[{index:{_id:'a'}},item(5),{index:{_id:'b'}},{body:'PRIVATE'}]);
await writer.call('PUT','/items/_doc/marker-2',item(2));
const second=await capture(writer,raw=>raw.includes('"marker-2"'));
const ids=[...Array.from({length:COUNT},(_,n)=>`item-${n}`),...Array.from({length:30},(_,n)=>`item-late-${n}`),...ODD,'edge','marker-1','marker-2'];
const expected={items:await contents(writer,'items',ids),fresh:await contents(writer,'fresh',['a','b'])};
const expectedMapping=await writer.text('GET','/_mapping');
await writer.stop();

function restore(file,name) {
  const run=spawnSync(resolve(binary),['--data',join(work,name),'--restore',file],{encoding:'utf8',timeout:120000});
  assert.equal(run.status,0,run.stderr);
  return start('--data',join(work,name));
}
let copy=await restore(first,'copy');
const changed=40+30+ODD.length+1+3+1, total=COUNT-25+30+ODD.length+3+1+2;
const counts={indexes:3,indexes_created:1,indexes_widened:1,written:changed+2,deleted:25,already:0,unchanged:total-changed-2};
// Without --apply it only says what it would do.
assert.deepEqual(advance(copy,first,second,0,false),{applied:false,...counts});
assert.equal(JSON.parse(await copy.text('GET','/items/_count')).count,COUNT+ODD.length+2);

// Every refusal comes before the first write.
let refusals=0;
const refuse=(from,to,reason,env)=>{
  assert.match(advance(copy,from,to,1,true,env),reason);
  refusals++;
};
refuse(second,first,/an index is gone/);
refuse(second,second,/does not hold the earlier snapshot/);
refuse(first,forge(second,rows=>rows.map(row=>row.replace('"units":"long"','"units":"keyword"'))),/its fields changed/);
refuse(first,forge(second,rows=>rows.map(row=>row.replace(/^(\[null,"item-1400",.*),1\]$/,'$1,0]'))),/version did not increase/);
const broken=join(work,'broken.rsnap');
writeFileSync(broken,readFileSync(second,'utf8').replace('PRIVATE item 9"','PRIVATE item 8"'));
refuse(first,broken,/invalid snapshot/);
writeFileSync(broken,readFileSync(second,'utf8').slice(0,-40));
refuse(first,broken,/invalid snapshot/);
refuse(first,join(work,'absent'),/unavailable input/);
refuse(first,second,/did not answer as expected|physical index/,{RUSTSEARCH_TOKEN:'0'.repeat(64)});
refuse(first,second,/invalid/,{RUSTSEARCH_TOKEN:'short'});
// Somebody else's write to a document that must change, here with the same
// content and only another version, or one more document.
await copy.call('PUT','/items/_doc/item-7',item(7));
refuse(first,second,/does not hold the earlier snapshot/);
await copy.stop();
copy=await restore(first,'second-copy');
await copy.call('PUT','/items/_doc/stranger',item(9));
refuse(first,second,/does not hold the earlier snapshot/);
assert.equal(JSON.parse(await copy.text('GET','/items/_count')).count,COUNT+ODD.length+3);
await copy.stop();

// An interrupted run: the fields and a part of the documents arrived.
copy=await restore(first,'third-copy');
await copy.call('PUT','/items/_mapping',{properties:{stock:{type:'long'},seen:{properties:{at:{type:'date'}}}}});
await bulk(copy,'items',Array.from({length:10},(_,i)=>[{index:{_id:`item-${i*7}`,version:2,version_type:'external'}},{...item(i),body:'PRIVATE Caf\u00e9'}]).flat());
await bulk(copy,'items',Array.from({length:5},(_,i)=>({delete:{_id:`item-${i*7+1}`,version:2,version_type:'external'}})));
await copy.call('POST','/items/_refresh');
const began=performance.now();
const result=advance(copy,first,second,0);
const took=performance.now()-began;
assert.deepEqual(result,{applied:true,...counts,indexes_widened:0,written:counts.written-10,deleted:20,already:15,verified:total});
async function equal(node,label) {
  assert.deepEqual(await contents(node,'items',ids),expected.items,label);
  assert.deepEqual(await contents(node,'fresh',['a','b']),expected.fresh,label);
  assert.equal(await node.text('GET','/_mapping'),expectedMapping,label);
}
await equal(copy,'after advancing');
assert.equal((await copy.call('POST','/items/_search',{query:{match:{body:'cafe'}},size:0})).hits.total.value,40);
// Once there, nothing is left to do, also after a restart.
const done={applied:true,...counts,indexes_created:0,indexes_widened:0,written:0,deleted:0,already:counts.written+counts.deleted,verified:total};
assert.deepEqual(advance(copy,first,second,0),done);
await copy.stop();
copy=await start('--data',join(work,'third-copy'));
await equal(copy,'after a restart');
assert.deepEqual(advance(copy,first,second,0),done);
// A difference that the plan cannot see is found by the final comparison.
await copy.call('PUT','/items/_doc/item-1500',item(3));
assert.match(advance(copy,first,second,1),/Nothing written, the target differs/);
await copy.stop();
console.log(`Incremental restore passed: ${total} documents in 3 indexes brought forward with ${result.written} writes and ${result.deleted} deletions after an interruption in ${Math.round(took)} ms, ${refusals} refusals without a write`);
