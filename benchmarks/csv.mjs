// Exercise the converter, then send its output to the real checkpointed importer.
import assert from 'node:assert/strict';
import {spawn, spawnSync} from 'node:child_process';
import {once} from 'node:events';
import {existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {createInterface} from 'node:readline';
import {fileURLToPath} from 'node:url';

const root = fileURLToPath(new URL('../',import.meta.url));
const dir = mkdtempSync(join(tmpdir(),'rs-csv-'));
const input = join(dir,'catalog.csv'), mapping = join(dir,'mapping.json'), output = join(dir,'catalog.ndjson');
const schema = {mappings:{properties:{
  ean:{type:'keyword'},name:{type:'text'},price:{type:'long'},
  rating:{type:'double'},live:{type:'boolean'},day:{type:'date'}
}}};
const header = 'name,ean,price,rating,live,day\r\n';
const record = '"PRIVATE-DATA, ""Crème""\r\n☀",000042,9007199254740993,1.25,true,2024-02-29\r\n';
const secret = 'PRIVATE-DATA';
const binary = resolve(process.env.CARGO_TARGET_DIR || join(root,'target'),'debug/rustsearch');
function run(tool,args,error) {
  const env = {...process.env};
  delete env.RUSTSEARCH_TOKEN;
  const cmd = spawnSync(process.execPath,[join(root,'tools',tool+'.mjs'),...args],{encoding:'utf8',timeout:30000,env});
  const text = cmd.stdout+cmd.stderr;
  assert.ok(!text.includes(secret),'sensitive row logged');
  assert.equal(cmd.status,error ? 1 : 0,text);
  if (error) assert.match(text,error);
}
function convert(path=output,error) {
  run('csv',[input,mapping,'ean',path],error);
}
let cli;
try {
  writeFileSync(mapping,JSON.stringify(schema));
  writeFileSync(input,'\ufeff'+header+record+'""' + ',000043,,,,\n' +
    'low,000044,-9223372036854775808,-1e-2,false,2026-07-14\n' +
    'high,000045,9223372036854775807,0,true,2026-08-03');
  convert();
  const bytes = readFileSync(output,'utf8');
  assert.equal(statSync(output).mode & 0o077,0);
  assert.match(bytes,/"price":9007199254740993[,}]/);
  assert.match(bytes,/"price":-9223372036854775808[,}]/);
  assert.match(bytes,/"price":9223372036854775807[,}]/);
  const lines=bytes.split('\n');
  assert.equal(lines.length,9);
  assert.equal(lines.at(-1),'');
  assert.deepEqual(JSON.parse(lines[0]),{index:{_id:'000042'}});
  assert.equal(JSON.parse(lines[1]).name,'PRIVATE-DATA, "Crème"\r\n☀');
  assert.deepEqual(JSON.parse(lines[3]),{name:'',ean:'000043',price:null,rating:null,live:null,day:null});
  convert(output,/exists/);
  assert.equal(readFileSync(output,'utf8'),bytes);

  const other=join(dir,'other.ndjson');
  const split='a'.repeat(65535-Buffer.byteLength(header)-1)+'🥝';
  writeFileSync(input,header+'"'+split+'\nquoted",1,1,1,false,2025-01-02\n');
  convert(other);
  assert.equal(JSON.parse(readFileSync(other,'utf8').split('\n')[1]).name,split+'\nquoted');

  const invalid=join(dir,'invalid.ndjson');
  for (const [csv,error] of [
    [header,/data record/],
    [header.replace('name','ean')+record,/duplicate/],
    [header.replace('name,','')+record,/header/],
    [header.replace('name','extra')+record,/header/],
    [header+record+'PRIVATE-DATA,id,1',/column count/],
    [header+record+'PRIVATE-DATA,id,1,2,true,,',/column count/],
    [header+record+'"PRIVATE-DATA',/quote/],
    [header+record+'"PRIVATE-DATA"extra,1,,,,',/quote/],
    [header+record+'PRI"VATE,1,,,,',/quote/],
    [header+record+'hello,1,,,,\r',/CRLF/],
    [header+record.replace('000042','bad id'),/ID/],
    [header+record.replace('9007199254740993','9223372036854775808'),/long/],
    [header+record.replace('1.25','1e999'),/double/],
    [header+record.replace('true','yes'),/boolean/],
    [header+record.replace('2024-02-29','2023-02-29'),/date/],
    [Buffer.concat([Buffer.from(header+record),Buffer.from([0xc3,0x28]),Buffer.from(',2,,,,')]),/UTF-8/],
    [header+'"'+ 'a'.repeat(1024*1024),/1 MiB/],
    [header+'"'+ '\t'.repeat(550000)+'",1,,,,',/1 MiB/]
  ]) {
    writeFileSync(input,csv);
    convert(invalid,error);
    assert.ok(!existsSync(invalid));
  }
  writeFileSync(mapping,JSON.stringify({mappings:{properties:{ean:{type:'long'}}}}));
  writeFileSync(input,'ean\n00001\n');
  convert(invalid,/keyword/);
  writeFileSync(mapping,'{"mappings":{"properties":{"ean":{"type":"long","type":"keyword"}}}}');
  convert(invalid,/Duplicate mapping/);
  writeFileSync(mapping,Buffer.from([0xc3,0x28]));
  convert(invalid,/UTF-8/);
  writeFileSync(mapping,JSON.stringify(schema));
  assert.ok(!readdirSync(dir).some(f=>f.startsWith('.rustsearch-csv-')));

  cli=spawn(binary,['--data',join(dir,'data'),'--bind','127.0.0.1:0'],{stdio:['ignore','pipe','inherit']});
  const greeting=createInterface({input:cli.stdout});
  const [line]=await once(greeting,'line',{signal:AbortSignal.timeout(10000)});
  greeting.close();
  assert.match(line,/^RustSearch listening on http:\/\/127\.0\.0\.1:[0-9]+$/);
  const port=line.split(':').at(-1);
  const args=[port,'catalog',output,mapping,join(dir,'progress.sqlite')];
  run('import',args);
  run('import',[...args,'--resume']);
  const get=path=>fetch('http://127.0.0.1:'+port+path,{redirect:'error',signal:AbortSignal.timeout(5000)});
  assert.equal((await (await get('/catalog/_count')).json()).count,4);
  const stored=await (await get('/catalog/_source/000042')).text();
  assert.equal(JSON.parse(stored).ean,'000042');
  assert.equal(JSON.parse(stored).name,JSON.parse(lines[1]).name);
  assert.match(stored,/"price":9007199254740993[,}]/);
  writeFileSync(input,header+record+record);
  convert(invalid);
  run('import',[port,'duplicates',invalid,mapping,join(dir,'duplicates.sqlite')],/Duplicate input ID/);
  assert.equal((await get('/duplicates')).status,404);
  console.log('CSV passed: typed records, exact IDs and integers, escaped UTF-8, atomic failures, import and resume');
} finally {
  if (cli?.pid && cli.exitCode===null && cli.signalCode===null) {
    cli.kill('SIGINT');
    await once(cli,'close',{signal:AbortSignal.timeout(10000)});
  }
  rmSync(dir,{recursive:true,force:true});
}
