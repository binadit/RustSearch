// Local operator tool. The input and destination are exclusively owned by this import.
import {isDeepStrictEqual} from 'node:util';
import {createHash,randomBytes} from 'node:crypto';
import {openSync, closeSync, readSync, fstatSync, lstatSync, realpathSync} from 'node:fs';
import {DatabaseSync} from 'node:sqlite';
import {request} from 'node:http';

const LIMIT=1024*1024;
const decoder=new TextDecoder('utf-8',{fatal:true});
const sha=bytes=>createHash('sha256').update(bytes).digest('hex');
class ImportError extends Error {}
function check(ok,message) {
  if (!ok) throw new ImportError(message);
}
// serde_json keeps integer literals in the i64/u64 range exact in _source.
// Outside that range it stores an f64, even for an integer-looking token.
function lossless(_key,value,context) {
  if (typeof value === 'number' && !Number.isSafeInteger(value) &&
      context.source.length <= 20 && /^-?[0-9]+$/.test(context.source)) {
    const integer=BigInt(context.source);
    if (integer >= -9223372036854775808n && integer <= 18446744073709551615n) return integer;
  }
  return value;
}
function object(bytes,item) {
  try {
    const value=JSON.parse(decoder.decode(bytes),lossless);
    if (value && typeof value==='object' && !Array.isArray(value)) return value;
  } catch { /* Do not echo source bytes or JSON syntax diagnostics. */ }
  throw new ImportError('Invalid input JSON object at '+item);
}

function identity(stats) {
  check(stats.isFile() && stats.size>0n && stats.size<=BigInt(Number.MAX_SAFE_INTEGER),
    'Input must be a non-empty regular file');
  return [stats.dev,stats.ino,stats.size,stats.mtimeNs,stats.ctimeNs].join(':');
}
function fileId(path) {return identity(lstatSync(path,{bigint:true}));}
function bytesAt(fd,start,length) {
  check(Number.isSafeInteger(length) && length>0 && length<=LIMIT,'Invalid batch length');
  const bytes=Buffer.allocUnsafe(length);
  for (let done=0; done<length;) {
    const n=readSync(fd,bytes,done,length-done,start+done);
    check(n>0,'Input length mismatch');
    done+=n;
  }
  return bytes;
}

// Do not use readline: a missing newline must never allocate an unbounded line.
function* lines(fd,size,hash) {
  const line=Buffer.allocUnsafe(LIMIT);
  let length=0;
  for (let pos=0;pos<size;) {
    const chunk=bytesAt(fd,pos,Math.min(65536,size-pos));
    hash.update(chunk);
    pos+=chunk.length;
    for (let i=0;i<chunk.length;) {
      const newline=chunk.indexOf(10,i);
      const end=newline===-1?chunk.length:newline+1;
      check(length+end-i<=LIMIT,'Input line exceeds 1 MiB');
      length+=chunk.copy(line,length,i,end);
      i=end;
      if (newline!==-1) {
        yield line.subarray(0,length);
        length=0;
      }
    }
  }
  check(!length,'Input needs a final newline');
}

// Spill uniqueness checks and batch boundaries to disk. The first pair forms
// its own batch so its revision can identify this particular destination.
function preflight(db,fd,size) {
  db.exec(`CREATE TABLE ids(id TEXT PRIMARY KEY) WITHOUT ROWID;
    CREATE TABLE batches(offset INTEGER PRIMARY KEY, length INTEGER, total INTEGER, hash TEXT);
    CREATE TABLE progress(offset INTEGER, rows INTEGER, manifest TEXT, seal TEXT);`);
  const unique=db.prepare('INSERT OR IGNORE INTO ids VALUES (?)');
  const record=db.prepare('INSERT INTO batches VALUES (?,?,?,?)');
  const digest=createHash('sha256');
  const input=lines(fd,size,digest);
  let offset=0, length=0, count=0, total=0, anchor, batch=createHash('sha256');
  function flush() {
    record.run(offset,length,total,batch.digest('hex'));
    offset+=length;
    batch=createHash('sha256');
    length=0;
    count=0;
  }
  for (const header of input) {
    const item='item '+(total+1);
    const meta=object(header,item);
    const id=meta.index?._id;
    check(Object.keys(meta).length===1 && typeof id==='string' && Object.keys(meta.index).length===1 &&
      /^[A-Za-z0-9][A-Za-z0-9._:-]{0,511}$/.test(id),'Invalid input: expected index and stable _id at '+item);
    check(unique.run(id).changes===1,'Duplicate input ID at '+item);
    const action=Buffer.from(header);
    const source=input.next().value;
    check(source && source.length+action.length<=LIMIT,'Missing or oversized input source at '+item);
    object(source,item);
    if (!total) anchor=id;
    if (length+action.length+source.length>LIMIT) flush();
    batch.update(action).update(source);
    length+=action.length+source.length;
    total++;
    count++;
    if (total===1 || count===256) flush();
  }
  if (length) flush();
  check(total>0 && offset===size,'Input has no complete records');
  return {anchor,total,digest:digest.digest('hex')};
}

function remote(port,index,token) {
  return (method,path,body=Buffer.alloc(0),marker)=>new Promise((resolve,reject)=>{
    const req=request({
      host:'127.0.0.1',port:Number(port),method,path:path==='/' ? '/' : '/'+index+path,agent:false,
      signal:AbortSignal.timeout(60000),
      headers:{'content-type':path.startsWith('/_bulk')?'application/x-ndjson':'application/json',
        ...(marker?{'X-RustSearch-Import-Id':marker}:{}),
        'content-length':body.length,...(token?{authorization:'Bearer '+token}:{})}
    },async res=>{
      try {
        let text='';
        res.setEncoding('utf8');
        for await (const chunk of res) {
          text+=chunk;
          check(text.length<=2*LIMIT,'Oversized server response');
        }
        let data;
        try {data=JSON.parse(text,lossless);} catch {throw new ImportError('Invalid response, HTTP '+res.statusCode);}
        resolve({status:res.statusCode,data});
      } catch (error) {reject(error);}
    });
    req.on('error',()=>reject(new ImportError('Connection failed or timed out; checkpoint not advanced')));
    req.end(body);
  });
}

function save(db,manifest,offset,rows) {
  const text=JSON.stringify(manifest);
  const seal=sha(JSON.stringify([text,offset,rows]));
  db.prepare('INSERT OR REPLACE INTO progress(rowid,offset,rows,manifest,seal) VALUES(1,?,?,?,?)')
    .run(offset,rows,text,seal);
  db.exec('COMMIT');
  if (rows) console.log('committed rows='+rows+' offset='+offset);
  else console.log('import intent committed');
  db.exec('BEGIN EXCLUSIVE');
}

async function ingest(db,source,fd,settings,mapping,send,resume) {
  const unchanged=()=>check(fileId(source)===settings.identity &&
    identity(fstatSync(fd,{bigint:true}))===settings.identity,'Input identity mismatch');
  const size=Number(fstatSync(fd,{bigint:true}).size);
  const read=batch=>{
    unchanged();
    const bytes=bytesAt(fd,batch.offset,batch.length);
    check(sha(bytes)===batch.hash,'Input batch hash mismatch');
    return bytes;
  };
  // Exclusive locking mode retains the file lock across COMMIT, including
  // while awaiting an HTTP acknowledgement. The OS releases it on SIGKILL.
  try {
    db.exec('PRAGMA locking_mode=EXCLUSIVE; PRAGMA synchronous=FULL; PRAGMA cache_size=-4096; PRAGMA trusted_schema=OFF; BEGIN EXCLUSIVE;');
  } catch (error) {
    if (error.errcode===5 || error.errcode===6) throw new ImportError('Checkpoint in use by another process');
    throw error;
  }
  if (!resume) {
    const intent={...preflight(db,fd,size),settings,marker:randomBytes(32).toString('hex')};
    unchanged();
    save(db,intent,0,0);
  }
  const state=db.prepare('SELECT * FROM progress WHERE rowid=1').get();
  check(state && sha(JSON.stringify([state.manifest,state.offset,state.rows]))===state.seal,
    'Checkpoint integrity mismatch');
  const manifest=JSON.parse(state.manifest);
  check(JSON.stringify(settings)===JSON.stringify(manifest.settings),'Input, mapping or target checkpoint mismatch');
  if (resume) {
    const digest=createHash('sha256');
    for (let pos=0;pos<size;pos+=LIMIT) digest.update(bytesAt(fd,pos,Math.min(LIMIT,size-pos)));
    check(digest.digest('hex')===manifest.digest,'Input hash mismatch');
  }
  let {offset,rows}=state;
  const next=db.prepare('SELECT * FROM batches WHERE offset=?');
  const target=async()=>{
    const result=await send('GET','/_mapping');
    const marker=result.data?.[settings.index]?.mappings?._meta?.rustsearch_import_id;
    check(result.status===200 && marker===manifest.marker,'Target index marker mismatch');
  };
  check(typeof manifest.marker==='string' && /^[a-f0-9]{64}$/.test(manifest.marker),'Invalid checkpoint marker');
  if (rows===0) {
    check(offset===0,'Invalid bootstrap checkpoint');
    const first=next.get(0);
    const pair=read(first);
    const sourceBytes=pair.subarray(pair.indexOf(10)+1);
    const root=await send('GET','/');
    check(root.status===200 && root.data.name==='RustSearch','Expected local RustSearch with index creation rights');
    const existing=await send('GET','/_mapping');
    if(existing.status===404 && existing.data?.error?.type==='index_not_found_exception') {
      const spec=object(mapping,'mapping');
      spec.mappings._meta={rustsearch_import_id:manifest.marker};
      unchanged();
      const made=await send('PUT','',Buffer.from(JSON.stringify(spec)));
      check(made.status===200 && made.data.acknowledged===true,'Cannot create index, HTTP '+made.status+'; expected new dedicated index');
    } else {
      check(resume,'Cannot create index: expected a new dedicated index');
    }
    await target();
    const count=await send('GET','/_count');
    check(count.status===200 && [0,1].includes(count.data.count),'Unexpected target count during bootstrap');
    if(count.data.count===0) {
      unchanged();
      const result=await send('PUT','/_create/'+manifest.anchor,sourceBytes,manifest.marker);
      check(result.status===201 && result.data._id===manifest.anchor,
        'First input item failed, HTTP '+result.status+'; no document was replaced');
    }
    const anchor=await send('GET','/_doc/'+manifest.anchor);
    check(anchor.status===200 && anchor.data._id===manifest.anchor &&
      isDeepStrictEqual(object(sourceBytes,'anchor'),anchor.data._source) &&
      Number.isSafeInteger(anchor.data._primary_term) && Number.isSafeInteger(anchor.data._seq_no),
      'Target anchor mismatch during bootstrap');
    const confirmed=await send('GET','/_count');
    check(confirmed.status===200 && confirmed.data.count===1,'Unexpected target count during bootstrap');
    await target();
    unchanged();
    manifest.term=anchor.data._primary_term;
    manifest.seq=anchor.data._seq_no;
    offset=first.length;
    rows=1;
    save(db,manifest,offset,rows);
  }
  for (;;) {
    unchanged();
    await target();
    const anchor=await send('GET','/_doc/'+manifest.anchor);
    check(anchor.status===200 && anchor.data._primary_term===manifest.term &&
      anchor.data._seq_no===manifest.seq,'Target index revision mismatch');
    if (offset===size) {
      const result=await send('GET','/_count');
      check(rows===manifest.total && result.status===200 && result.data.count===rows,'Final target count mismatch');
      db.exec('COMMIT');
      console.log('complete rows='+rows);
      return;
    }
    const batch=next.get(offset);
    check(batch && batch.total>rows && batch.total<=rows+256,'Checkpoint offset mismatch');
    const bytes=read(batch);
    const {status,data}=await send('POST','/_bulk?refresh=true',bytes,manifest.marker);
    check(status===200 && Array.isArray(data.items) && data.items.length===batch.total-rows,
      'Bulk response failed at offset '+offset+', HTTP '+status);
    let pos=0;
    for (const [i,row] of data.items.entries()) {
      const nl=bytes.indexOf(10,pos);
      const expected=object(bytes.subarray(pos,nl),rows+i+1).index._id;
      pos=bytes.indexOf(10,nl+1)+1;
      const item=row.index;
      const type=item?.error?.type==='mapper_parsing_exception'?'mapper_parsing_exception':'item failure';
      check(item?._id===expected && [200,201].includes(item.status) && !item.error,
        'Partial bulk error at item '+(rows+i+1)+', HTTP '+Number(item?.status)+' '+type+
        '; other rows may have committed; checkpoint remains at byte '+offset);
    }
    check(data.errors===false && pos===bytes.length,'Bulk acknowledgement mismatch');
    unchanged();
    offset+=batch.length;
    rows=batch.total;
    save(db,manifest,offset,rows);
  }
}

async function main(args) {
  const [port,index,source,schema,checkpoint,flag]=args;
  check(args.length===5 || (args.length===6 && flag==='--resume'),
    'Usage: node tools/import.mjs PORT INDEX FILE.ndjson MAPPING.json CHECKPOINT.sqlite [--resume]');
  check(/^[1-9][0-9]{0,4}$/.test(port) && Number(port)<=65535,'Invalid local port');
  check(/^[a-z0-9][a-z0-9_.-]{0,127}$/.test(index) && index!=='healthz','Invalid index');
  const token=process.env.RUSTSEARCH_TOKEN;
  check(token===undefined || /^[0-9a-f]{64}$/.test(token),'Invalid token format');
  const settings={format:2,port,index,source:realpathSync(source),identity:fileId(source)};
  fileId(schema);
  const map=openSync(schema,'r');
  let mapping;
  try {mapping=bytesAt(map,0,fstatSync(map).size);}
  finally {closeSync(map);}
  const spec=object(mapping,'mapping');
  check(spec.mappings?.properties && !Object.hasOwn(spec.mappings,'_meta'),'Invalid mapping: _meta is reserved for importer ownership');
  settings.mapping=sha(mapping);
  if (!flag) {
    try { closeSync(openSync(checkpoint,'wx',0o600)); }
    catch {throw new ImportError('Cannot reserve new checkpoint; use --resume only with an existing valid checkpoint');}
  }
  const info=lstatSync(checkpoint);
  check(info.isFile() && !(info.mode & 0o077),'Checkpoint must be a private regular file');
  const fd=openSync(source,'r');
  const db=new DatabaseSync(realpathSync(checkpoint));
  try {await ingest(db,source,fd,settings,mapping,remote(port,index,token),!!flag);}
  finally {db.close();closeSync(fd);}
}

try {await main(process.argv.slice(2));}
catch(error) {
  console.error(error instanceof ImportError ? error.message :
    'Import stopped: check file paths, exclusive access, SQLite checkpoint and server availability');
  process.exitCode=1;
}
