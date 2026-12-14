// Start our own authenticated CLI and interrupt a real import. No supplied endpoint.
import assert from 'node:assert/strict';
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

async function get(path) {
  const res=await fetch('http://127.0.0.1:'+port+path,{headers:{authorization:'Bearer '+token},
    signal:AbortSignal.timeout(10000),redirect:'error'});
  return {status:res.status,...await res.json()};
}

async function run({index='products',input=source,db=state,resume=false,interrupt=false,error}={}) {
  const args=[join(root,'tools/import.mjs'),port,index,input,mapping,db];
  if (resume) args.push('--resume');
  const child=spawn(process.execPath,args,{env:{...process.env,RUSTSEARCH_TOKEN:token},timeout:60000});
  let text='';
  child.stdout.on('data',data=>{
    text+=data;
    if (interrupt && text.includes('committed rows=')) child.kill('SIGKILL');
  });
  child.stderr.on('data',data=>{text+=data;});
  const [code,signal]=await once(child,'close');
  assert.ok(!text.includes(token) && !text.includes('PRIVATE-DATA'),'Sensitive information in output');
  if (interrupt) assert.equal(signal,'SIGKILL',text);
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

try {
  await writeFile(auth,token+' admin\n',{mode:0o600});
  const schema=JSON.stringify({mappings:{properties:{name:{type:'text'},amount:{type:'long'}}}});
  await writeFile(mapping,schema);
  const dataset=Array.from({length:1100},(_,i)=>row(i)).join('');
  await writeFile(source,dataset);
  await start();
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
  await run({index:'partial',db:partial,resume:true,error:/target index revision mismatch/i});
  assert.equal((await get('/partial/_doc/sku-2'))._seq_no,replacement._seq_no);

  for (const [i,bad] of [row(1)+row(1),'{"delete":{"_id":"x"}}\n','{"index":{}}\n{}\n',
          '{"index":{"_id":"x"}}\n','x'.repeat(1_048_577)].entries()) {
    await writeFile(source,bad);
    await run({index:'invalid',db:join(temp,'invalid'+i),error:/input/i});
    assert.equal((await get('/invalid')).status,404);
  }
  console.log('Import recovery passed: killed client, restarted server, 1100 unique rows, mismatch checks, partial retry and malformed input.');
} finally {
  await stop();
  await rm(temp,{recursive:true});
}
