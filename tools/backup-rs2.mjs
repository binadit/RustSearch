// Offline only. Require exclusive ownership of the store and trusted,
// stable ancestors. Preserve original bytes, including numeric lexemes.
import {createHash} from 'node:crypto';
import {constants as flags,closeSync,fstatSync,fsyncSync,linkSync,lstatSync,
  mkdtempSync,openSync,readSync,rmSync,writeFileSync} from 'node:fs';
import {dirname,join,resolve} from 'node:path';
import {crc32} from 'node:zlib';
import {parseResponse} from './export-json.mjs';

const MiB=1024*1024, maxBytes=256*MiB, maxLine=8*MiB, maxChunks=32768;
const sha=data=>createHash('sha256').update(data).digest('hex');
const digest=value=>typeof value==='string' && /^[a-f0-9]{64}$/.test(value);
const object=value=>value!==null && typeof value==='object' && !Array.isArray(value);
let published=false;
function check(value) { if (!value) throw new Error(); }
function stat(path) { return lstatSync(path,{throwIfNoEntry:false}); }
function directory(path) {
  const full=resolve(path);
  let current='/';
  for (const part of full.split('/').filter(Boolean)) {
    current=join(current,part);
    check(lstatSync(current).isDirectory());
  }
  return full;
}
function store(path) {
  const root=directory(path), s=lstatSync(root);
  check(s.uid===process.getuid() && (s.mode&0o777)===0o700);
  return root;
}
function syncDirectory(path) {
  const fd=openSync(path,flags.O_RDONLY|flags.O_DIRECTORY|flags.O_NOFOLLOW);
  try { fsyncSync(fd); } finally { closeSync(fd); }
}
function write(path,emit) {
  const fd=openSync(path,'wx',0o600);
  try {
    emit(bytes=>writeFileSync(fd,bytes));
    fsyncSync(fd);
  } finally { closeSync(fd); }
}
function read(path,limit,consume,privateObject=false) {
  const s=lstatSync(path,{bigint:true});
  check(s.isFile() && s.size>0 && s.size<=limit);
  if (privateObject) check(s.uid===BigInt(process.getuid()) && (s.mode&0o777n)===0o600n);
  const fd=openSync(path,flags.O_RDONLY|flags.O_NOFOLLOW|flags.O_NONBLOCK);
  try {
    const before=fstatSync(fd,{bigint:true});
    check(before.isFile() && before.ino===s.ino && before.dev===s.dev && before.ctimeNs===s.ctimeNs);
    const result=consume(fd,Number(s.size));
    const after=fstatSync(fd,{bigint:true});
    check(s.size===after.size && s.ctimeNs===after.ctimeNs && s.mtimeNs===after.mtimeNs);
    return result;
  } finally { closeSync(fd); }
}
function verified(path,id,limit) {
  return read(path,limit,(fd,size)=>{
    const data=Buffer.allocUnsafe(size);
    for (let at=0;at<size;) {
      const n=readSync(fd,data,at,size-at);
      check(n>0);
      at+=n;
    }
    check(sha(data)===id);
    return data;
  },true);
}

function* lines(fd,size) {
  const buf=Buffer.allocUnsafe(Math.min(maxLine,size));
  let used=0;
  while (size>0) {
    const n=readSync(fd,buf,used,Math.min(65536,buf.length-used,size));
    check(n>0);
    size-=n;
    let start=0;
    for (let i=used;i<used+n;i++) {
      if (buf[i]!==10) continue;
      yield buf.subarray(start,i+1);
      start=i+1;
    }
    used+=n;
    buf.copy(buf,0,start,used);
    used-=start;
  }
  check(!used);
}

// Check framing, record kinds and the native trailing CRC. RustSearch's
// offline restore remains the authority for mapping and document semantics.
function inspect(path,accept) {
  return read(path,maxBytes,(fd,bytes)=>{
    const chunks=[], hash=createHash('sha256'), block=Buffer.allocUnsafe(65536);
    const names=new Set();
    let used=0,crc=0,header=false,inside=false,finished=false;
    function flush(data) {
      check(chunks.length<maxChunks);
      const id=sha(data);
      chunks.push(id);
      accept(id,data);
      used=0;
    }
    for (const line of lines(fd,bytes)) {
      check(!finished);
      const row=parseResponse(line,64,262144);
      if (!header) {
        check(Array.isArray(row) && row.length===1 && typeof row[0]==='string' && /^rs2-[a-zA-Z0-9]{20}$/.test(row[0]));
        header=true;
      } else if (!Array.isArray(row)) {
        check(!inside && line.equals(Buffer.from(String(crc)+'\n')));
        finished=true;
      } else if (row.length===3) {
        check(!inside && typeof row[0]==='string' && /^[a-z0-9][a-z0-9_.-]{0,127}$/.test(row[0]));
        check(!names.has(row[0]) && names.size<32 && object(row[1]) && typeof row[2]==='boolean');
        names.add(row[0]);
        inside=true;
      } else if (row.length===2) {
        check(inside && row[0]===null && object(row[1]));
        inside=false;
      } else {
        check(inside && row.length===4 && row[0]===null && typeof row[1]==='string' && object(row[2]));
        check(Number.isInteger(row[3]) && row[3]>=0);
      }
      hash.update(line);
      if (!finished) crc=crc32(line,crc);
      if (used && used+line.length>block.length) flush(block.subarray(0,used));
      if (line.length>block.length) flush(line);
      else {
        used+=line.copy(block,used);
        // Line-based anchors let chunk boundaries align again after a change.
        if (used>=8192 && (crc32(line)&31)===0) flush(block.subarray(0,used));
      }
    }
    check(finished);
    if (used) flush(block.subarray(0,used));
    return {format:'rs2-chunks-v1',bytes,sha256:hash.digest('hex'),chunks};
  });
}
function encoded(record) { return Buffer.from(JSON.stringify(record)+'\n'); }
function publish(from,to) {
  linkSync(from,to);
  published=true;
}

function save(input,root,stage) {
  const file=resolve(input);
  directory(dirname(file));
  let added=0;
  const pending=new Set(),seen=new Set();
  const record=inspect(file,(id,block)=>{
    if (seen.has(id)) return;
    seen.add(id);
    const name='c-'+id, path=join(root,name);
    if (stat(path)) verified(path,id,maxLine);
    else {
      write(join(stage,name),emit=>emit(block));
      pending.add(name);
      added+=block.length;
    }
  });
  const body=encoded(record), manifest=sha(body), target=join(root,'m-'+manifest);
  if (stat(target)) {
    check(!pending.size);
    verified(target,manifest,3*MiB);
  } else {
    const staged=join(stage,'manifest');
    write(staged,emit=>emit(body));
    for (const name of pending) publish(join(stage,name),join(root,name));
    syncDirectory(root);
    publish(staged,target);
  }
  syncDirectory(root);
  return {manifest,bytes:record.bytes,chunks:record.chunks.length,new_bytes:added,reused_bytes:record.bytes-added};
}

function restore(root,id,target,stage) {
  check(digest(id) && !stat(target));
  const body=verified(join(root,'m-'+id),id,3*MiB);
  const {format,bytes,sha256,chunks}=parseResponse(body,2,100000);
  check(format==='rs2-chunks-v1' && Number.isSafeInteger(bytes) && bytes>0 && bytes<=maxBytes && digest(sha256));
  check(Array.isArray(chunks) && chunks.length && chunks.length<=maxChunks && chunks.every(digest));
  const path=join(stage,'snapshot');
  write(path,emit=>{
    let remaining=bytes;
    for (const chunk of chunks) {
      const block=verified(join(root,'c-'+chunk),chunk,Math.min(remaining,maxLine));
      remaining-=block.length;
      emit(block);
    }
    check(!remaining);
  });
  check(encoded(inspect(path,()=>{})).equals(body));
  publish(path,target);
  syncDirectory(dirname(target));
  return {bytes,sha256};
}

function run([op,a,b,c]) {
  check(flags.O_NOFOLLOW && flags.O_NONBLOCK && flags.O_DIRECTORY && process.getuid);
  const saving=op==='save';
  check(saving?process.argv.length===5:op==='restore' && process.argv.length===6);
  const root=store(saving?b:a);
  const parent=saving?dirname(root):directory(dirname(resolve(c)));
  check(saving || (parent!==root && !parent.startsWith(root+'/')));
  const stage=mkdtempSync(join(parent,'.rs2-stage-'));
  try { return saving?save(a,root,stage):restore(root,b,resolve(c),stage); }
  finally { rmSync(stage,{recursive:true}); }
}
try {
  process.umask(0o077);
  process.stdout.write(JSON.stringify(run(process.argv.slice(2)))+'\n');
} catch {
  process.stderr.write(published?'Backup publication uncertain, inspect destination before retrying\n':'Invalid or unavailable rs2 backup\n');
  process.exitCode=published?2:1;
}
