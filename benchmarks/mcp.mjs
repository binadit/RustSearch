// Disposable loopback CLI only. Never print credentials or protocol traffic.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {randomBytes} from 'node:crypto';
import {chmod, mkdtemp, rm, symlink, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {createServer} from 'node:http';
import {once} from 'node:events';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {fileURLToPath,pathToFileURL} from 'node:url';

assert.ok([3,4].includes(process.argv.length),'Usage: node benchmarks/mcp.mjs RUSTSEARCH_BINARY [SDK_DIR]');
// Only import an explicitly selected local installation of the official TypeScript SDK.
const sdk=process.argv[3] && pathToFileURL(resolve(process.argv[3],'dist/esm')+'/');
const dir=await mkdtemp(join(tmpdir(),'rustsearch-mcp-'));
const bridge=fileURLToPath(new URL('../tools/mcp.mjs',import.meta.url));
const keys=['admin','read:catalog','read:catalog read:other','read:catalog write:catalog','read:other'];
const tokens=keys.map(()=>randomBytes(32).toString('hex'));
const [admin,reader,multi,writer,other]=tokens;
const guard={'x-rustsearch-physical-read':'v1'};
const privateFile=(name,text)=>writeFile(join(dir,name),text,{mode:0o600});
const rpc=(id,method,params)=>({jsonrpc:'2.0',id,method,params});
const init=rpc(1,'initialize',{protocolVersion:'2025-11-25',clientInfo:{name:'probe',version:'1'},capabilities:{}});
const ready=rpc(undefined,'notifications/initialized');
const args={field:'title',text:'red',filter:{field:'sku',value:'A'}};
const tool=(id,name,values=args)=>rpc(id,'tools/call',{name,arguments:values});
const search=(id,values)=>tool(id,'rustsearch_search',values);
const count=(id,values)=>tool(id,'rustsearch_count',values);
const grouped={...args,buckets:['sku'],distinct_by:'sku'};
const groups=(id,values=grouped)=>tool(id,'rustsearch_group_counts',values);
const names=['rustsearch_search','rustsearch_count','rustsearch_group_counts'];

const command=(port,file)=>[bridge,'--port',String(port),'--index','catalog','--key-file',join(dir,file)];

async function invoke(port,messages,file='reader',invalid=false) {
  const cmd=command(port,file);
  const child=spawn(process.execPath,cmd,{timeout:15000});
  const exit=new Promise(resolve=>child.once('close',resolve));
  let out='',err='';
  child.stdout.on('data',chunk=>{out+=chunk;});
  child.stderr.on('data',chunk=>{err+=chunk;});
  child.stdin.on('error',()=>{});
  child.stdin.end(messages.map(m=>typeof m==='string'?m:JSON.stringify(m)).join('\n')+'\n');
  const code=await exit;
  assert.ok(tokens.every(token=>!out.includes(token)&&!err.includes(token)),'credential disclosed');
  assert.ok(!out.includes('RESTRICTED')&&!err.includes('RESTRICTED'),'unapproved data disclosed');
  if(invalid) {
    assert.ok(code!==0 && code!==null && !out);
    return;
  }
  assert.ok(code===0&&!err,'unexpected bridge failure');
  return out.trimEnd().split('\n').map(line=>{
    assert.ok(Buffer.byteLength(line)<=65536);
    return JSON.parse(line);
  });
}

// Invalid messages have no usable request ID. The MCP schema permits
// omission of id on errors but rejects a literal null.
async function protocolErrors() {
  const replies=await invoke(1,['{','x'.repeat(20000),{},rpc(null,'ping'),rpc('ok','ping'),
    {...rpc(9,'ping'),extra:true},rpc('bad-method',42),{...rpc(0,'ping'),jsonrpc:'1.0'},
    {...rpc(reader,'ping'),extra:true},rpc('a'.repeat(129),42),rpc(false,42)]);
  assert.equal(replies.length,11);
  for(const [i,code] of [-32700,-32600,-32600,-32600].entries()) {
    assert.equal(replies[i].error.code,code);
    assert.equal(Object.hasOwn(replies[i],'id'),false,'unexpected id on an uncorrelated error');
  }
  assert.equal(replies[4].id,'ok');
  assert.deepEqual(replies.slice(5,8).map(r=>r.id),[9,'bad-method',0]);
  for(const reply of replies.slice(5)) assert.equal(reply.error.code,-32600);
  for(const reply of replies.slice(8)) assert.equal(Object.hasOwn(reply,'id'),false);
  if(sdk) {
    const {JSONRPCMessageSchema}=await import(new URL('types.js',sdk));
    for(const reply of replies) JSONRPCMessageSchema.parse(reply);
  }
}

async function clientProbe(port,reference,total) {
  const {Client}=await import(new URL('client/index.js',sdk));
  const {StdioClientTransport}=await import(new URL('client/stdio.js',sdk));
  const client=new Client({name:'rustsearch-probe',version:'1'});
  const transport=new StdioClientTransport({
    command:process.execPath,args:command(port,'reader'),stderr:'ignore'
  });
  const call=(name,values=args)=>client.callTool({name,arguments:values},undefined,{timeout:10000});
  const read=result=>{
    assert.ok(!result.isError);
    assert.equal(result.content[0].type,'text');
    return JSON.parse(result.content[0].text);
  };
  try {
    await client.connect(transport,{timeout:10000});
    assert.equal(client.getServerVersion().name,'rustsearch-stdio');
    await client.ping();
    const listing=await client.listTools();
    assert.deepEqual(listing.tools.map(t=>t.name),names);
    const [page,amount]=await Promise.all([call('rustsearch_search'),call('rustsearch_count')]);
    assert.deepEqual(read(page).hits,reference.hits);
    assert.equal(read(amount).count,total.count);
    assert.deepEqual(read(await call('rustsearch_group_counts',grouped)),{
      scope:'whole_result',matched_rows:1,
      groups:[{field:'sku',sum_other_doc_count:0,buckets:[{key:'A',doc_count:1,distinct_count:1}]}]
    });
    await assert.rejects(call('rustsearch_count',{...args,limit:1}),err=>err.code===-32602);
    assert.equal((await call('rustsearch_search',{...args,field:'unmapped'})).isError,true);
    await client.ping();
  } finally {
    await client.close();
  }
  console.log('Official MCP client stdio handshake, tools, REST parity and error recovery passed');
}

async function probe(port,auth) {
  async function send(method,path,body,status=200,token=admin,headers={}) {
    const res=await fetch('http://127.0.0.1:'+port+path,{method,headers:{
      'content-type':'application/json',authorization:'Bearer '+token,...headers
    },body:typeof body==='string'?body:JSON.stringify(body),redirect:'error',signal:AbortSignal.timeout(10000)});
    assert.equal(res.status,status,method+' '+path+' returned '+res.status);
    if(status!==200) return;
    if(headers===guard) assert.equal(res.headers.get('x-rustsearch-physical-read'),'v1');
    return res.json();
  }
  if(!auth) {
    await send('POST','/catalog/_count',{},403,reader,guard);
    return;
  }
  for(const name of ['catalog','other']) {
    await send('PUT','/'+name,{mappings:{properties:{title:{type:'text'},sku:{type:'keyword'},notes:{type:'text'},
      start:{type:'date'},end:{type:'date'},code:{type:'long'},tag:{type:'keyword'}}}});
  }
  await send('PUT','/other/_doc/0',{title:'red',sku:'A',notes:'RESTRICTED'},201);
  for(const [id,title,sku] of [[1,'red bicycle','A'],[2,'red car','B'],[3,'green','A']]) {
    await send('PUT','/catalog/_doc/'+id,{title,sku},201);
  }
  const query={bool:{must:[{match:{title:'red'}}],filter:[{term:{sku:'A'}}]}};
  const reference=await send('POST','/catalog/_search',{query,size:5},200,reader);
  const total=await send('POST','/catalog/_count',{query},200,reader,guard);
  assert.equal(total.count,1);
  if(sdk) await clientProbe(port,reference,total);
  for(const token of [multi,writer,admin,other]) {
    await send('POST','/catalog/_count',{},403,token,guard);
  }
  await send('POST','/catalog/_search?typed_keys=true',{},403,reader,guard);
  await send('GET','/catalog/_count',undefined,403,reader,guard);
  await send('POST','/catalog/_count',{},403,reader,{'x-rustsearch-physical-read':'no'});
  await send('POST','/other/_search',{},403,reader,guard);
  const lines=await invoke(port,[search(0),init,ready,rpc(2,'ping'),rpc(3,'tools/list'),search(4),count(5),
    search(6,{field:'title',text:'red',limit:1}),rpc(7,'bad'),'{','x'.repeat(20000),rpc(8,'ping')]);
  assert.equal(lines.length,11);
  const [before,hello,ping,list,page,amount,limited,unknown,broken,huge,last]=lines;
  assert.ok(before.error);
  assert.equal(hello.result.protocolVersion,init.params.protocolVersion);
  assert.deepEqual(ping.result,{});
  assert.deepEqual(list.result.tools.map(t=>t.name),names);
  for(const t of list.result.tools) assert.equal(t.inputSchema.additionalProperties,false);
  const read=r=>JSON.parse(r.result.content[0].text);
  assert.deepEqual(read(page).hits,reference.hits);
  assert.equal(read(amount).count,total.count);
  assert.equal(read(limited).hits.hits.length,1);
  assert.equal(read(limited).hits.total.value,2);
  assert.equal(unknown.error.code,-32601);
  assert.equal(broken.error.code,-32700);
  assert.ok(huge.error);
  assert.equal(last.id,8);
  const malformed=[search(1,{...args,index:'other'}),count(2,{...args,limit:1}),tool(3,'delete'),
    search(4,{...args,field:'../other'}),search(5,{...args,text:' '}),search(6,{...args,limit:11}),
    search(7,{...args,filter:{field:'sku',value:{term:'A'}}}),search(8,{...args,url:'http://example.invalid'})];
  for(const options of [
    {buckets:[]},{buckets:['sku','sku']},{buckets:['a','b','c','d']},{buckets:['../other']},
    {distinct_by:1},{aggs:{}},{index:'other'},{validity:{start:'start',end:'end',at:0}},
    {validity:{start:'start',end:'end',at:'2025-02-29'}},{validity:{start:'a',end:'a',at:2025}},
    {validity:{start:'a',end:'b',at:2025,query:{}}},{validity:{start:'a',end:'b',at:{gte:2025}}}
  ]) malformed.push(groups(malformed.length+1,{...grouped,...options}));
  const rejected=await invoke(port,[init,ready,...malformed]);
  assert.equal(rejected.length,1+malformed.length);
  for(const m of rejected.slice(1)) assert.equal(m.error.code,-32602);
  for(const file of ['admin','wrong','link','open','many']) await invoke(port,[init],file,true);
  await invoke('http://example.invalid',[init],'reader',true);
  const dated={...grouped,text:'dated',buckets:['code','tag'],validity:{start:'start',end:'end',at:'2024-02-29'}};
  const tags=Array.from({length:11},(_,i)=>'tag'+i);
  const event={title:'dated',sku:'A',start:'2024-02-29',end:'2024-03-01',tag:tags,code:'long'};
  const raw=JSON.stringify(event).replace('"long"','9223372036854775807');
  await send('PUT','/catalog/_doc/current',raw,201);
  await send('PUT','/catalog/_doc/past',{...event,start:'2024-01-01',end:'2024-02-29',code:1},201);
  await send('PUT','/catalog/_doc/future',{...event,start:'2024-03-01',end:'2024-03-02',code:2},201);
  await send('PUT','/catalog/_doc/filtered',{...event,sku:'B',code:3},201);
  const [,active,failed,numbered]=await invoke(port,[init,ready,groups(2,dated),groups(3,{...dated,distinct_by:'start'}),groups(4,{...dated,distinct_by:'code'})]);
  assert.deepEqual(read(numbered).groups[0].buckets,[{key:'9223372036854775807',doc_count:1,distinct_count:1}]);
  const result=read(active);
  assert.equal(result.matched_rows,1);
  assert.deepEqual(result.groups[0].buckets,[{key:'9223372036854775807',doc_count:1,distinct_count:1}]);
  assert.equal(result.groups[1].buckets.length,10);
  assert.equal(result.groups[1].sum_other_doc_count,1);
  assert.equal(failed.result.isError,true);
  const wide={title:'oversize',sku:'A',tag:tags.slice(0,10).map(tag=>tag+'x'.repeat(7000))};
  await send('PUT','/catalog/_doc/wide',wide,201);
  const [,overflow,retry]=await invoke(port,[init,ready,
    groups(2,{...grouped,text:'oversize',buckets:['tag']}),groups(3,dated)]);
  assert.equal(overflow.result.isError,true);
  assert.deepEqual(read(retry),result);
  const denied=async file=>{
    const messages=await invoke(port,[init,ready,count(2),search(3),groups(4)],file);
    assert.ok(messages[1].result.isError && messages[2].result.isError && messages[3].result.isError);
  };
  await denied('mislabeled');
  await send('PUT','/catalog/_doc/big',{title:'large',sku:'A',notes:'word '.repeat(4800)},201);
  for(let i=1;i<=2;i++) await send('PUT','/catalog/_doc/big'+i,{title:'large',sku:'A',notes:'word '.repeat(4800)},201);
  const large=await invoke(port,[init,ready,search(2,{field:'title',text:'large'}),count(3)]);
  assert.equal(large[1].result.isError,true);
  assert.equal(read(large[2]).count,1);
  await send('DELETE','/catalog');
  await send('PUT','/other/_alias/catalog',{});
  assert.equal((await send('POST','/catalog/_count',{},200,reader)).count,1);
  await denied('reader');
}

async function run(auth) {
  const options=['--bind','127.0.0.1:0','--data',join(dir,auth?'data':'open-data')];
  if(auth) options.push('--auth-file',join(dir,'server'));
  const child=spawn(resolve(process.argv[2]),options,{stdio:['ignore','pipe','ignore']});
  const closed=new Promise(resolve=>child.once('close',resolve));
  child.on('error',()=>{});
  const lines=createInterface({input:child.stdout});
  try {
    const greeting=(await lines[Symbol.asyncIterator]().next()).value;
    assert.ok(greeting);
    await probe(greeting.split(':').at(-1),auth);
  } finally {
    lines.close();
    child.kill('SIGINT');
    await closed;
  }
}

async function responseGuards() {
  let round=0;
  const server=createServer((req,res)=>{
    req.resume();
    const step=round++;
    if(step>0) res.setHeader('x-rustsearch-physical-read','v1');
    const notes=['RESTRICTED',reader,'"'.repeat(20000)][step];
    const hit={_index:'catalog',_source:{notes}};
    const raw=JSON.stringify({_shards:{failed:0},timed_out:false,hits:{hits:[hit]}});
    // The last HTTP response fits before JSON-RPC escaping, but not after.
    assert.ok(raw.length<65536);
    res.end(raw);
  });
  server.listen(0,'127.0.0.1');
  await once(server,'listening');
  try {
    const replies=await invoke(server.address().port,[init,ready,search(2),search(3),search(4)]);
    assert.equal(round,3);
    assert.equal(replies.length,4);
    for(const reply of replies.slice(1)) assert.equal(reply.result.isError,true);
  } finally {
    server.close();
  }
}

try {
  const row=i=>tokens[i]+' '+keys[i]+'\n';
  await privateFile('server',keys.map((_,i)=>row(i)).join(''));
  await privateFile('reader',row(1));
  await privateFile('admin',row(0));
  await privateFile('many',row(2));
  await privateFile('wrong',row(4));
  await privateFile('mislabeled',multi+' read:catalog\n');
  await symlink(join(dir,'reader'),join(dir,'link'));
  await writeFile(join(dir,'open'),row(1),{mode:0o644});
  await chmod(join(dir,'open'),0o644);
  await protocolErrors();
  await run(true);
  await run(false);
  await responseGuards();
  console.log('MCP stdio scoped search, count and grouped counts, access control, limits and filter parity passed');
} finally {
  await rm(dir,{recursive:true,force:true});
}
