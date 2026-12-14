// Offline CSV to index/source NDJSON. No network access or whole-file buffering.
import {randomUUID} from 'node:crypto';
import {closeSync, constants, fstatSync, fsyncSync, linkSync, lstatSync, openSync,
  readSync, unlinkSync, writeSync} from 'node:fs';
import {dirname, join} from 'node:path';

const LIMIT=1024*1024;
const decoder=new TextDecoder('utf-8',{fatal:true,ignoreBOM:true});
class CsvError extends Error {}
function check(ok,message) {
  if (!ok) throw new CsvError(message);
}
function decode(bytes,where) {
  try {return decoder.decode(bytes);}
  catch {throw new CsvError('Invalid UTF-8 at '+where);}
}
function identity(stat) {
  check(stat.isFile() && stat.size<=BigInt(Number.MAX_SAFE_INTEGER),'Expected a regular input file');
  return [stat.dev,stat.ino,stat.size,stat.mtimeNs,stat.ctimeNs].join(':');
}
function readFile(path,consume) {
  const id=identity(lstatSync(path,{bigint:true}));
  const fd=openSync(path,constants.O_RDONLY|constants.O_NOFOLLOW|constants.O_NONBLOCK);
  try {
    const stat=fstatSync(fd,{bigint:true});
    check(identity(stat)===id,'Input changed before conversion');
    const result=consume(fd,Number(stat.size));
    check(identity(fstatSync(fd,{bigint:true}))===id && identity(lstatSync(path,{bigint:true}))===id,
      'Input changed during conversion');
    return result;
  } finally {closeSync(fd);}
}
function read(fd,buffer,size) {
  for (let offset=0;offset<size;) {
    const n=readSync(fd,buffer,offset,size-offset);
    check(n>0,'Unexpected end of input');
    offset+=n;
  }
}
function mapping(fd,size) {
  check(size>0 && size<=LIMIT,'Expected mapping up to 1 MiB');
  const bytes=Buffer.allocUnsafe(size);
  read(fd,bytes,size);
  const text=decode(bytes,'mapping').replace(/^\uFEFF/,'');
  let spec;
  try {spec=JSON.parse(text);}
  catch {throw new CsvError('Invalid mapping JSON');}
  const object=v=>v && typeof v==='object' && !Array.isArray(v);
  const only=(obj,key)=>object(obj) && Object.hasOwn(obj,key) && Object.keys(obj).length===1;
  check(only(spec,'mappings') && only(spec.mappings,'properties') && object(spec.mappings.properties),
    'Expected mappings.properties without extra options');
  const types=new Map();
  for (const [name,field] of Object.entries(spec.mappings.properties)) {
    check(Buffer.byteLength(name)<=128 && /^(?!_)[\p{L}\p{N}_@-]+$/u.test(name),'Invalid flat mapping field');
    check(only(field,'type') && ['keyword','text','long','double','boolean','date'].includes(field.type),
      'Unsupported mapping field type or options');
    types.set(name,field.type);
  }
  check(types.size>=1 && types.size<=256,'Expected 1 to 256 mapping fields');
  // This flat grammar has exactly two container keys and two keys per
  // column. No accepted name or type contains a colon. Reject extra members
  // that JSON.parse would silently discard as duplicate object keys.
  let members=0;
  for (const c of text) if (c===':') members++;
  check(members===2+2*types.size,'Duplicate mapping keys');
  return types;
}

// Parse delimiters as bytes. Decode only complete fields, so UTF-8, quotes,
// and CRLF can cross chunk boundaries. Strip a BOM only at offset zero.
function* rows(fd,size) {
  const chunk=Buffer.allocUnsafe(65536), field=Buffer.allocUnsafe(LIMIT);
  let row=[], length=0, record=1, consumed=0, quoted=false, closed=false, cr=false;
  function finish() {
    check(row.length<256,'Too many columns at record '+record);
    row.push(decode(field.subarray(0,length),'record '+record));
    length=0;
    closed=false;
  }
  for (let offset=0;offset<size;) {
    const count=Math.min(chunk.length,size-offset);
    read(fd,chunk,count);
    let pos=offset===0 && count>=3 && chunk[0]===239 && chunk[1]===187 && chunk[2]===191 ? 3 : 0;
    offset+=count;
    for (;pos<count;pos++) {
      const b=chunk[pos];
      if (cr) {
        check(b===10,'Expected CRLF after record '+(record-1));
        cr=false;
        continue;
      }
      if (++consumed>LIMIT) throw new CsvError('CSV record exceeds 1 MiB at record '+record);
      if (quoted) {
        if (b===34) {quoted=false; closed=true;}
        else field[length++]=b;
      } else if (b===34) {
        if (closed) field[length++]=34;
        else check(length===0,'Unexpected quote at record '+record);
        quoted=true;
        closed=false;
      } else if (b===44) {
        finish();
      } else if (b===10 || b===13) {
        finish();
        yield row;
        cr=b===13;
        record++;
        row=[];
        consumed=0;
      } else {
        if (closed) throw new CsvError('Unexpected data after closing quote at record '+record);
        field[length++]=b;
      }
    }
  }
  check(!cr,'Expected CRLF at end of input');
  check(!quoted,'Unclosed quote at record '+record);
  if (consumed) {
    finish();
    yield row;
  }
}

function typed(value,type,record,column) {
  if (type==='text') return value;
  const message='Invalid '+type+' at record '+record+', column '+column;
  if (type==='keyword') {
    check(Buffer.byteLength(value)<=8192,message);
    return value;
  }
  if (!value) return null;
  switch (type) {
    case 'long': {
      check(value.length<=20 && /^-?(0|[1-9]\d*)$/.test(value),message);
      const n=BigInt(value);
      check(n>=-9223372036854775808n && n<=9223372036854775807n,message);
      return JSON.rawJSON(String(n));
    }
    case 'double': {
      check(/^-?(0|[1-9]\d*)(\.\d+)?([Ee][+-]?\d+)?$/.test(value),message);
      const n=Number(value);
      check(Number.isFinite(n) && (n!==0 || !/[1-9]/.test(value.split(/[Ee]/,1)[0])),message);
      return JSON.rawJSON(value);
    }
    case 'boolean':
      check(value==='true' || value==='false',message);
      return value==='true';
    case 'date': {
      check(/^\d{4}-\d{2}-\d{2}$/.test(value) && value>='1677-09-22' && value<='2262-04-11',message);
      const date=new Date(value+'T00:00:00Z');
      check(Number.isFinite(date.getTime()) && date.toISOString().slice(0,10)===value,message);
      return value;
    }
    default: throw new CsvError('Unsupported type');
  }
}

function convert(fd,size,types,idColumn,out) {
  const input=rows(fd,size);
  const header=input.next().value;
  check(header && new Set(header).size===header.length,'Missing or duplicate CSV header');
  check(header.length===types.size && header.every(key=>types.has(key)),'CSV header must match mapping');
  const idAt=header.indexOf(idColumn);
  let total=0;
  for (const row of input) {
    const record=total+2;
    check(row.length===header.length,'Wrong column count at record '+record);
    const id=row[idAt];
    check(/^[A-Za-z0-9][A-Za-z0-9._:-]{0,511}$/.test(id),'Invalid ID at record '+record);
    const source=Object.create(null);
    for (const [i,name] of header.entries()) source[name]=typed(row[i],types.get(name),record,i+1);
    const pair=Buffer.from(JSON.stringify({index:{_id:id}})+'\n'+JSON.stringify(source)+'\n');
    check(pair.length<=LIMIT,'NDJSON pair exceeds 1 MiB at record '+record);
    for (let offset=0;offset<pair.length;) {
      const n=writeSync(out,pair,offset,pair.length-offset);
      check(n>0,'Incomplete output write');
      offset+=n;
    }
    total++;
  }
  check(total>0,'Expected at least one data record');
  return total;
}

function main(args) {
  check(args.length===4,'Usage: node tools/csv.mjs INPUT.csv MAPPING.json ID_COLUMN OUTPUT.ndjson');
  const [path,schema,idColumn,output]=args;
  const tmp=join(dirname(output),'.rustsearch-csv-'+randomUUID());
  const fd=openSync(tmp,'wx',0o600);
  try {
    let count;
    try {
      count=readFile(schema,(map,bytes)=>{
        const types=mapping(map,bytes);
        check(types.get(idColumn)==='keyword','ID column must be mapped as keyword');
        return readFile(path,(input,size)=>convert(input,size,types,idColumn,fd));
      });
      fsyncSync(fd);
    } finally {closeSync(fd);}
    // Unlike rename, link fails atomically if another writer already published.
    try {linkSync(tmp,output);}
    catch (error) {
      if (error.code==='EEXIST') throw new CsvError('Output already exists');
      throw error;
    }
    console.log('Converted records='+count);
  } finally {unlinkSync(tmp);}
}

try {main(process.argv.slice(2));}
catch (error) {
  console.error(error instanceof CsvError ? error.message :
    'Conversion stopped: check file paths, access, free space and hard link support');
  process.exitCode=1;
}
