// Start our own authenticated CLI and interrupt a real import. No supplied endpoint.
import assert from 'node:assert/strict';
import {createServer, request} from 'node:http';
import {spawn} from 'node:child_process';
import {once} from 'node:events';
import {randomBytes} from 'node:crypto';
import {mkdtemp, writeFile, copyFile, rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {createInterface} from 'node:readline';
import {DatabaseSync} from 'node:sqlite';

const root = fileURLToPath(new URL('../',import.meta.url));
const binary = resolve(process.env.CARGO_TARGET_DIR || join(root,'target'),'debug/rustsearch');
const temp = await mkdtemp(join(tmpdir(),'rs-import-test-'));
const token = randomBytes(32).toString('hex');
const source = join(temp,'source.ndjson'), mapping = join(temp,'mapping.json');
const auth = join(temp,'keys'), state = join(temp,'progress.sqlite');
let cli, port = '0';

async function start(directory='data') {
  cli = spawn(binary,['--data',join(temp,directory),'--bind','127.0.0.1:'+port,'--auth-file',auth],
    {stdio:['ignore','pipe','inherit']});
  const lines=createInterface({input:cli.stdout});
  const [line]=await once(lines,'line',{signal:AbortSignal.timeout(10000)});
  lines.close();
  assert.match(line,/^RustSearch listening on http:\/\/127\.0\.0\.1:[0-9]+$/);
  port=line.split(':').at(-1);
}

async function stop() {
  if (cli?.pid && cli.exitCode===null && cli.signalCode===null) {
    cli.kill('SIGINT');
    await once(cli,'close',{signal:AbortSignal.timeout(10000)});
  }
}

async function get(path,method='GET',body) {
  const res=await fetch('http://127.0.0.1:'+port+path,{method,body:JSON.stringify(body),headers:{'content-type':'application/json',authorization:'Bearer '+token},
    signal:AbortSignal.timeout(10000),redirect:'error'});
  return {status:res.status,...await res.json()};
}

async function run({index='products',input=source,db=state,resume=false,interrupt=false,error,endpoint=port,capture}={}) {
  const args=[join(root,'tools/import.mjs'),endpoint,index,input,mapping,db];
  if (resume) args.push('--resume');
  const child=spawn(process.execPath,args,{env:{...process.env,RUSTSEARCH_TOKEN:token},timeout:60000});
  capture?.(child);
  let text='';
  child.stdout.on('data',data=>{
    text+=data;
    if (interrupt && text.includes('committed rows=')) child.kill('SIGKILL');
  });
  child.stderr.on('data',data=>{text+=data;});
  const [code,signal]=await once(child,'close');
  assert.ok(!text.includes(token) && !text.includes('PRIVATE-DATA'),'Sensitive information in output');
  if (interrupt || capture) assert.equal(signal,'SIGKILL',text);
  else if (error) {
    assert.equal(code,1,text);
    assert.match(text,error);
  } else assert.equal(code,0,text);
}

function checkpoint(db=state) {
  const sql=new DatabaseSync(db);
  try {return sql.prepare('SELECT offset, rows FROM progress').get();}
  finally {sql.close();}
}
function row(i,amount=i) {
  return JSON.stringify({index:{_id:'sku-'+i}})+'\r\n'+JSON.stringify({name:'PRIVATE-DATA café '+i,amount})+'\r\n';
}

// Withhold one real upstream response to stop the client exactly between
// the server's acknowledgement and the next local SQLite commit.
async function interruptBootstrap(index,phase,after) {
  let child,concurrentError;
  const writes=[];
  const proxy=createServer((incoming,outgoing)=>{
    if (incoming.method==='PUT' || incoming.method==='POST') {
      writes.push([incoming.url,incoming.headers['x-rustsearch-import-id']]);
    }
    const upstream=request({host:'127.0.0.1',port:Number(port),method:incoming.method,
      path:incoming.url,headers:{...incoming.headers,host:'127.0.0.1:'+port}},async response=>{
      const event=incoming.method+' '+incoming.url;
      if (event===phase && child) {
        response.resume();
        const owner=child;
        child=undefined;
        if(index==='before') {
          try {await run({...options,resume:true,error:/checkpoint in use/i});}
          catch(error) {concurrentError=error;}
        }
        owner.kill('SIGKILL');
        outgoing.destroy();
        return;
      }
      outgoing.writeHead(response.statusCode,response.headers);
      response.pipe(outgoing);
    });
    upstream.on('error',()=>outgoing.destroy());
    incoming.pipe(upstream);
  });
  proxy.listen(0,'127.0.0.1');
  await once(proxy,'listening');
  const options={index,endpoint:String(proxy.address().port),db:join(temp,index+'.sqlite')};
  try {
    await run({...options,capture:p=>{child=p;}});
    if(concurrentError) throw concurrentError;
    assert.equal(checkpoint(options.db).rows,0);
    await after({...options,resume:true});
    if (['before','empty','single'].includes(index)) {
      const expected=(await get('/'+index+'/_mapping'))[index].mappings._meta.rustsearch_import_id;
      assert.match(expected,/^[a-f0-9]{64}$/);
      assert.deepEqual(writes,[
        ['/'+index,undefined],
        ['/'+index+'/_create/sku-1',expected],
        ['/'+index+'/_bulk?refresh=true',expected]
      ]);
    }
  } finally {
    proxy.close();
    proxy.closeAllConnections();
  }
}

async function numericBootstrapTests() {
  await writeFile(mapping,JSON.stringify({mappings:{properties:{amount:{type:'double'}}}}));
  const pair=literal=>'{"index":{"_id":"a"}}\n{"amount":'+literal+'}\n';
  const decimals=Array.from({length:100},(_,i)=>(i+2)/13);
  await writeFile(source,pair(JSON.stringify(decimals)));
  await run({index:'decimals',db:join(temp,'decimals.sqlite')});
  assert.deepEqual((await get('/decimals/_doc/a'))._source.amount,decimals);
  // Keep the original literals. JSON.stringify(Number(...)) would round them
  // before the importer ever sees them.
  await writeFile(source,pair('18446744073709551616'));
  await run({index:'positive-overflow',db:join(temp,'overflow.sqlite')});
  await writeFile(source,pair('-9223372036854775809'));
  await interruptBootstrap('negative-overflow','PUT /negative-overflow/_create/a',async options=>{
    const before=await get('/negative-overflow/_doc/a');
    await run(options);
    assert.equal((await get('/negative-overflow/_doc/a'))._seq_no,before._seq_no);
  });
  for (const [index,initial,changed] of [
    ['unsigned-max','18446744073709551615','18446744073709551614'],
    ['signed-min','-9223372036854775808','-9223372036854775807'],
  ]) {
    assert.equal(Number(initial),Number(changed));
    await writeFile(source,pair(initial));
    await interruptBootstrap(index,'PUT /'+index+'/_create/a',async options=>{
      const response=await fetch('http://127.0.0.1:'+port+'/'+index+'/_doc/a',{
        method:'PUT',body:'{"amount":'+changed+'}',headers:{'content-type':'application/json',authorization:'Bearer '+token},
        signal:AbortSignal.timeout(10000),redirect:'error'
      });
      assert.equal(response.status,200);
      const replacement=await response.json();
      await run({...options,error:/anchor mismatch/i});
      assert.equal((await get('/'+index+'/_doc/a'))._seq_no,replacement._seq_no);
    });
  }
}

async function bootstrapTests() {
  await writeFile(source,row(1)+row(2));
  for (const [index,phase,count] of [
    ['before','GET /',0],
    ['empty','PUT /empty',0],
    ['single','PUT /single/_create/sku-1',1],
  ]) {
    await interruptBootstrap(index,phase,async options=>{
      if(index==='before') assert.equal((await get('/before')).status,404);
      else assert.equal((await get('/'+index+'/_count')).count,count);
      const old=count && await get('/'+index+'/_doc/sku-1');
      await stop();
      await start('replacement');
      await run(options);
      assert.equal((await get('/'+index+'/_count')).count,2);
      if(old) assert.equal((await get('/'+index+'/_doc/sku-1'))._seq_no,old._seq_no);
    });
  }
  await interruptBootstrap('changed','PUT /changed/_create/sku-1',async options=>{
    const replaced=await get('/changed/_doc/sku-1','PUT',{name:'changed',amount:100});
    await run({...options,error:/anchor mismatch/i});
    assert.equal((await get('/changed/_doc/sku-1'))._seq_no,replaced._seq_no);
    assert.equal((await get('/changed/_count')).count,1);
  });
  await interruptBootstrap('many','PUT /many/_create/sku-1',async options=>{
    await get('/many/_doc/unrelated','PUT',{amount:200});
    await run({...options,error:/unexpected.*count/i});
    assert.equal((await get('/many/_doc/sku-2')).status,404);
  });
  await interruptBootstrap('substitute','PUT /substitute',async options=>{
    await stop();
    await start('another-target');
    await run({index:'substitute',db:join(temp,'substitute-other.sqlite')});
    await run({...options,error:/marker mismatch/i});
  });
}

try {
  await writeFile(auth,token+' admin\n',{mode:0o600});
  const schema=JSON.stringify({mappings:{properties:{name:{type:'text'},amount:{type:'long'}}}});
  await start();
  await numericBootstrapTests();
  await writeFile(mapping,schema);
  const dataset=Array.from({length:1100},(_,i)=>row(i)).join('');
  await writeFile(source,dataset);
  await run({interrupt:true});
  await stop();
  await start();
  const saved=checkpoint();
  assert.ok(saved.rows>=1 && saved.rows<1100);
  assert.equal(saved.offset,Buffer.byteLength(Array.from({length:saved.rows},(_,i)=>row(i)).join('')));
  const first=await get('/products/_doc/sku-0');
  const corrupt=join(temp,'corrupt.sqlite');
  await copyFile(state,corrupt);
  const sql=new DatabaseSync(corrupt);
  sql.exec('UPDATE progress SET offset=offset+1');
  sql.close();
  await run({resume:true,db:corrupt,error:/integrity mismatch/i});
  await run({resume:true,index:'wrong',error:/mismatch/i});
  await run({error:/checkpoint/i});
  await run({db:join(temp,'other.sqlite'),error:/create index/i});
  await run({db:join(temp,'other.sqlite'),resume:true,error:/marker mismatch/i});
  const copy=join(temp,'copy');
  await copyFile(source,copy);
  await run({resume:true,input:copy,error:/mismatch/i});
  await writeFile(mapping,schema+' ');
  await run({resume:true,error:/mismatch/i});
  await writeFile(mapping,schema);
  await run({resume:true});
  assert.equal(checkpoint().offset,Buffer.byteLength(dataset));
  assert.equal((await get('/products/_count')).count,1100);
  assert.equal((await get('/products/_doc/sku-0'))._seq_no,first._seq_no);
  const last=await get('/products/_doc/sku-1099');
  assert.equal(last._source.amount,1099);
  await run({resume:true});
  assert.equal((await get('/products/_doc/sku-1099'))._seq_no,last._seq_no);
  await writeFile(source,dataset.replace('café','càfé'));
  await run({resume:true,error:/mismatch/i});
  assert.equal((await get('/products/_count')).count,1100);

  const partial=join(temp,'partial.sqlite');
  await writeFile(source,row(1)+row(2)+row(3,'PRIVATE-DATA'));
  await run({index:'partial',db:partial,error:/item 3.*400.*mapper_parsing_exception/i});
  assert.equal(checkpoint(partial).rows,1);
  assert.equal((await get('/partial/_count')).count,2);
  await run({index:'partial',db:partial,resume:true,error:/item 3.*400/i});
  assert.equal((await get('/partial/_count')).count,2);

  // Same endpoint and index name but a new index identity must fail before writes.
  await stop();
  await start('replacement');
  await run({index:'partial',db:join(temp,'replacement.sqlite'),error:/item 3.*400/i});
  const replacement=await get('/partial/_doc/sku-2');
  await run({index:'partial',db:partial,resume:true,error:/target index marker mismatch/i});
  assert.equal((await get('/partial/_doc/sku-2'))._seq_no,replacement._seq_no);

  await bootstrapTests();
  for (const [i,bad] of [row(1)+row(1),'{"delete":{"_id":"x"}}\n','{"index":{}}\n{}\n',
          '{"index":{"_id":"x"}}\n','x'.repeat(1_048_577)].entries()) {
    await writeFile(source,bad);
    await run({index:'invalid',db:join(temp,'invalid'+i),error:/input/i});
    assert.equal((await get('/invalid')).status,404);
  }
  console.log('Import recovery passed: three bootstrap SIGKILL boundaries, exclusive checkpoints, restarted CLI, 1100 unique rows, mismatch checks, partial retry and malformed input.');
} finally {
  await stop();
  await rm(temp,{recursive:true});
}
