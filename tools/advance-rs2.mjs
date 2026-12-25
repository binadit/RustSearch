// Bring a restored copy of one rs2 snapshot forward to a later snapshot by
// writing only what differs. Loopback only. The target must be idle.
import {constants as flags,closeSync,fstatSync,openSync,readSync} from 'node:fs';
import {request} from 'node:http';
import {isDeepStrictEqual} from 'node:util';
import {crc32} from 'node:zlib';
import {parseResponse} from './export-json.mjs';

const MiB=1024*1024, maxBytes=256*MiB, maxRow=7*MiB;
const object=value=>value!==null && typeof value==='object' && !Array.isArray(value);
let wrote=false;
// Reasons never contain names, IDs or values from the data.
class Refusal extends Error {}
function check(value,reason='invalid snapshot, target answer or arguments') {
  if (!value) throw new Refusal(reason);
}
// Keep numbers as written. A plain JSON string cannot equal one.
class Lexeme { constructor(text) { this.text=text; } }
const exact=(_key,value,context)=>typeof value==='number'?new Lexeme(context.source):value;
const whole=value=>{
  check(value instanceof Lexeme && /^\d{1,19}$/.test(value.text));
  return BigInt(value.text);
};
const parse=bytes=>parseResponse(bytes,64,262144,exact);

function load(path) {
  const fd=openSync(path,flags.O_RDONLY|flags.O_NOFOLLOW|flags.O_NONBLOCK);
  try {
    const before=fstatSync(fd,{bigint:true});
    check(before.isFile() && before.size>0n && before.size<=BigInt(maxBytes));
    const data=Buffer.allocUnsafe(Number(before.size));
    for (let at=0;at<data.length;) {
      const n=readSync(fd,data,at,data.length-at);
      check(n>0);
      at+=n;
    }
    const after=fstatSync(fd,{bigint:true});
    check(after.size===before.size && after.ctimeNs===before.ctimeNs);
    return data;
  } finally { closeSync(fd); }
}

// Name to schema, live rows and recent deletions. A row keeps the bytes of
// its source, so that numbers reach the target as the snapshot has them.
function snapshot(path) {
  const data=load(path), indexes=new Map();
  let current=null,header=false,finished=false,crc=0;
  for (let start=0;start<data.length;) {
    const end=data.indexOf(10,start);
    check(end>=0 && !finished);
    const line=data.subarray(start,end+1);
    start=end+1;
    const row=parse(line);
    if (!header) {
      check(Array.isArray(row) && row.length===1 && /^rs2-[a-zA-Z0-9]{20}$/.test(row[0]),'expected two rs2 snapshots');
      header=true;
    } else if (!Array.isArray(row)) {
      check(!current && line.equals(Buffer.from(crc+'\n')));
      finished=true;
    } else if (row.length===3) {
      check(!current && typeof row[0]==='string' && /^[a-z0-9][a-z0-9_.-]{0,127}$/.test(row[0]));
      check(!indexes.has(row[0]) && object(row[1]));
      current={schema:schemaOf(row[1]),rows:new Map(),deleted:null};
      indexes.set(row[0],current);
    } else if (row.length===2) {
      check(current && row[0]===null && object(row[1]));
      current.deleted=new Map(Object.entries(row[1]).map(([id,mark])=>[id,whole(mark.version)]));
      current=null;
    } else {
      check(current && row.length===4 && row[0]===null && typeof row[1]==='string' && object(row[2]));
      check(!current.rows.has(row[1]));
      // [null,"ID",{source},version]
      let at=7;
      while (line[at]!==34) at+=line[at]===92?2:1;
      const source=line.subarray(at+2,line.lastIndexOf(44));
      check(source[0]===123 && source.at(-1)===125);
      current.rows.set(row[1],{source,version:whole(row[3])});
    }
    if (!finished) crc=crc32(line,crc);
  }
  check(finished);
  return indexes;
}

// A snapshot lists the type of every path. A vector carries its length.
function schemaOf(fields) {
  const schema=new Map();
  for (const [path,type] of Object.entries(fields)) {
    if (object(type)) {
      check(Object.keys(type).join()==='vector');
      schema.set(path,'vector:'+whole(type.vector));
    } else {
      check(typeof type==='string');
      schema.set(path,type);
    }
  }
  return schema;
}
const analyzed=/^rs_(fold|nl_stem|en_stem)_v1$/;
const isText=type=>type==='text' || analyzed.test(type??'');
function properties(schema) {
  const root={};
  for (const [path,type] of [...schema].sort(([a],[b])=>a<b?-1:1)) {
    const parent=path.slice(0,-8);
    if (path.endsWith('.keyword') && isText(schema.get(parent))) continue;
    let at=root;
    const parts=path.split('.'), name=parts.pop();
    for (const part of parts) {
      const next=Object.hasOwn(at,part)?at[part]:(at[part]={});
      at=next.properties??(next.properties={});
    }
    const field=at[name]={};
    if (type==='nested') Object.assign(field,{type,properties:{}});
    else if (type.startsWith('vector:')) Object.assign(field,{type:'knn_vector',dimension:Number(type.slice(7))});
    else if (isText(type)) {
      field.type='text';
      if (type!=='text') field.analyzer=type;
      if (schema.has(path+'.keyword')) field.fields={keyword:{type:'keyword'}};
    } else field.type=type;
  }
  return root;
}
function flatten(fields,prefix='',schema=new Map()) {
  for (const [name,field] of Object.entries(fields)) {
    const path=prefix+name;
    if (field.type==='knn_vector') schema.set(path,'vector:'+whole(field.dimension));
    else if (field.type==='text') {
      schema.set(path,field.analyzer??'text');
      if (field.fields) schema.set(path+'.keyword','keyword');
    } else if (field.type && field.type!=='object') schema.set(path,field.type);
    if (field.properties) flatten(field.properties,path+'.',schema);
  }
  return schema;
}
const covers=(wide,narrow)=>[...narrow].every(([path,type])=>wide.get(path)===type);
const same=(a,b)=>a.size===b.size && covers(a,b);

// What to write per index. Every write must raise the version, because the
// target refuses anything else.
function plan(before,after) {
  for (const name of before.keys()) {
    check(after.has(name),'an index is gone in the later snapshot, use a full restore');
  }
  const steps=[];
  for (const [name,next] of after) {
    const known=before.get(name), old=known??{schema:new Map(),rows:new Map(),deleted:new Map()};
    check(covers(next.schema,old.schema),'an index was recreated or its fields changed, use a full restore');
    const changes=new Map();
    for (const [id,row] of next.rows) {
      const was=old.rows.get(id);
      if (was && was.version===row.version && was.source.equals(row.source)) continue;
      check(row.source.length<=maxRow,'a document is too large for this tool, use a full restore');
      const floor=was?.version ?? old.deleted.get(id);
      check(floor===undefined || row.version>floor,'a version did not increase, use a full restore');
      changes.set(id,row);
    }
    for (const [id,was] of old.rows) {
      if (next.rows.has(id)) continue;
      // The history of a deletion lasts a minute, so it can be missing.
      const version=next.deleted.get(id) ?? was.version+1n;
      check(version>was.version,'a version did not increase, use a full restore');
      changes.set(id,{source:null,version});
    }
    steps.push({name,known:Boolean(known),old,next,changes});
  }
  return steps;
}

function client(port) {
  const token=process.env.RUSTSEARCH_TOKEN;
  check(/^[1-9]\d{0,4}$/.test(port) && Number(port)<=65535);
  check(token===undefined || /^[a-f0-9]{64}$/.test(token));
  return (method,path,body='',type='application/json')=>new Promise((resolve,reject)=>{
    const fail=()=>reject(new Refusal('the target did not answer as expected'));
    const req=request({hostname:'127.0.0.1',port:Number(port),agent:false,path,method,
      signal:AbortSignal.timeout(60000),headers:{...(token?{authorization:'Bearer '+token}:{}),
        'content-type':type,'content-length':Buffer.byteLength(body)}},res=>{
      const parts=[];
      let size=0;
      res.on('error',fail);
      res.on('data',part=>{
        size+=part.length;
        if (size>32*MiB) res.destroy(new Error());
        else parts.push(part);
      });
      res.on('end',()=>{
        try {
          check(res.complete && !res.headers['content-encoding']);
          resolve({status:res.statusCode,body:parseResponse(Buffer.concat(parts),72,4194304,exact)});
        } catch { fail(); }
      });
    });
    req.on('error',fail).end(body);
  });
}
function* groups(items,size,count,bytes) {
  let batch=[],used=0;
  for (const item of items) {
    const n=size(item);
    if (batch.length && (batch.length===count || used+n>bytes)) {
      yield batch;
      batch=[];
      used=0;
    }
    batch.push(item);
    used+=n;
  }
  if (batch.length) yield batch;
}
const holds=(doc,row)=>row?.source
  ? doc.found===true && whole(doc._version)===row.version && isDeepStrictEqual(doc._source,parse(row.source))
  : doc.found===false;

async function fields(call,name) {
  const {status,body}=await call('GET','/'+name+'/_mapping');
  if (status===404) return null;
  check(status===200 && object(body) && Object.keys(body).join()===name,'the target name is not one physical index');
  return flatten(body[name].mappings.properties??{});
}
async function count(call,name) {
  const {status,body}=await call('POST','/'+name+'/_count','{}');
  check(status===200,'the target did not answer as expected');
  return Number(whole(body.count));
}
async function documents(call,name,ids,sizes,visit) {
  for (const batch of groups(ids,sizes,256,4*MiB)) {
    const {status,body}=await call('POST','/'+name+'/_mget',JSON.stringify({ids:batch}));
    check(status===200 && Array.isArray(body.docs) && body.docs.length===batch.length,'the target did not answer as expected');
    for (const [at,doc] of body.docs.entries()) {
      check(object(doc) && doc._id===batch[at] && !Object.hasOwn(doc,'error'),'the target did not answer as expected');
      visit(batch[at],doc);
    }
  }
}

// The target holds the earlier state, or part of the later one after an
// interrupted run. Anything else is somebody else's write.
async function compare(call,step) {
  const {name,known,old,next,changes}=step;
  const drift='the target does not hold the earlier snapshot, nothing was written by this run';
  const schema=await fields(call,name);
  if (!schema) {
    check(!known,drift);
    Object.assign(step,{create:true,widen:false,pending:[...changes.keys()],already:0});
    return;
  }
  check(same(schema,next.schema) || (known && same(schema,old.schema)),drift);
  const pending=[];
  let live=old.rows.size;
  const size=id=>Math.max(old.rows.get(id)?.source.length??0,changes.get(id).source?.length??0)+256;
  await documents(call,name,changes.keys(),size,(id,doc)=>{
    const row=changes.get(id);
    if (holds(doc,row)) live+=(row.source?1:0)-(old.rows.has(id)?1:0);
    else {
      check(holds(doc,old.rows.get(id)),drift);
      pending.push(id);
    }
  });
  check(await count(call,name)===live,drift);
  Object.assign(step,{create:false,widen:!same(schema,next.schema),pending,already:changes.size-pending.length});
}

async function write(call,{name,next,changes,pending}) {
  const line=id=>{
    const {source,version}=changes.get(id);
    const meta=`{"${source?'index':'delete'}":{"_id":${JSON.stringify(id)},"version":${version},"version_type":"external"}}\n`;
    return source?Buffer.concat([Buffer.from(meta),source,Buffer.from('\n')]):Buffer.from(meta);
  };
  for (const batch of groups(pending,id=>(changes.get(id).source?.length??0)+1024,1000,maxRow+1024)) {
    wrote=true;
    const {status,body}=await call('POST','/'+name+'/_bulk',Buffer.concat(batch.map(line)),'application/x-ndjson');
    check(status===200 && Array.isArray(body.items) && body.items.length===batch.length,'a write was refused or not confirmed');
    for (const [at,item] of body.items.entries()) {
      const row=item[changes.get(batch[at]).source?'index':'delete'];
      check(row?._id===batch[at] && ['200','201'].includes(row.status?.text),'a write was refused or not confirmed');
    }
  }
  check((await call('POST','/'+name+'/_refresh')).status===200,'the target did not refresh');
}

async function verify(call,{name,next}) {
  const wrong='the target differs from the later snapshot after writing';
  const schema=await fields(call,name);
  check(schema && same(schema,next.schema) && await count(call,name)===next.rows.size,wrong);
  await documents(call,name,next.rows.keys(),id=>next.rows.get(id).source.length+256,(id,doc)=>{
    check(holds(doc,next.rows.get(id)),wrong);
  });
}

async function run([earlier,later,port,apply,...rest]) {
  check(flags.O_NOFOLLOW && port && !rest.length && (apply===undefined || apply==='--apply'),
    'usage: node tools/advance-rs2.mjs EARLIER.rsnap LATER.rsnap PORT [--apply]');
  const call=client(port), steps=plan(snapshot(earlier),snapshot(later));
  for (const step of steps) await compare(call,step);
  const sum=pick=>steps.reduce((total,step)=>total+pick(step),0);
  const result={applied:false,indexes:steps.length,indexes_created:sum(step=>step.create?1:0),indexes_widened:sum(step=>step.widen?1:0),
    written:sum(step=>step.pending.filter(id=>step.changes.get(id).source).length),deleted:sum(step=>step.pending.filter(id=>!step.changes.get(id).source).length),
    already:sum(step=>step.already),unchanged:sum(step=>step.next.rows.size-[...step.changes.values()].filter(row=>row.source).length)};
  if (!apply) return result;
  // A target that cannot change its fields refuses before any document.
  for (const {name,next,create,widen} of steps) {
    if (!create && !widen) continue;
    const mapping={properties:properties(next.schema)};
    // Without an answer the change can still have been made.
    const before=wrote;
    wrote=true;
    const reply=create?await call('PUT','/'+name,JSON.stringify({mappings:mapping})):await call('PUT','/'+name+'/_mapping',JSON.stringify(mapping));
    if (reply.status>=400 && reply.status<500) wrote=before;
    check(reply.status===200,'the target refused an index or its fields');
  }
  for (const step of steps) if (step.pending.length) await write(call,step);
  for (const step of steps) await verify(call,step);
  return {...result,applied:true,verified:sum(step=>step.next.rows.size)};
}
try {
  process.stdout.write(JSON.stringify(await run(process.argv.slice(2)))+'\n');
} catch (error) {
  const reason=error instanceof Refusal?error.message:'invalid or unavailable input';
  process.stderr.write(wrote?`Advance incomplete, ${reason}. Fix the cause and run it again\n`:`Nothing written, ${reason}\n`);
  process.exitCode=wrote?2:1;
}
