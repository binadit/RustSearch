// Convert a narrow saved search export into a candidate request body only.
import {parseResponse} from './export-json.mjs';

const unsupported=new Error();
function requireShape(ok){ if(!ok) throw unsupported; }
function keys(obj,...allowed){
  requireShape(obj && typeof obj==='object' && !Array.isArray(obj) &&
    Object.keys(obj).every(k=>allowed.includes(k)));
}
const empty=a=>Array.isArray(a) && a.length===0;
const parse=bytes=>parseResponse(bytes,24,20000);
function convert(records,index){
  requireShape(records.length===2);
  const search=records.find(r=>r?.type==='search');
  const pattern=records.find(r=>r?.type==='index-pattern');
  for(const record of [search,pattern]){
    keys(record,'type','id','attributes','references','updated_at','version','migrationVersion');
    requireShape(typeof record.id==='string' && record.id.length>0);
  }
  keys(pattern.attributes,'title','fields','timeFieldName','sourceFilters','fieldFormatMap');
  const p=pattern.attributes;
  requireShape(p.title===index && empty(pattern.references) && p.timeFieldName==null &&
    (p.sourceFilters===undefined || p.sourceFilters==='[]') &&
    (p.fieldFormatMap===undefined || p.fieldFormatMap==='{}'));
  if(p.fields!==undefined){
    requireShape(typeof p.fields==='string');
    const fields=parse(Buffer.from(p.fields));
    requireShape(Array.isArray(fields) && fields.every(f=>f && f.scripted===false && !('script' in f)));
  }
  const a=search.attributes;
  keys(a,'title','description','columns','sort','kibanaSavedObjectMeta','hits','version');
  requireShape(empty(a.sort) && Array.isArray(a.columns) && a.columns.length===1 && a.columns[0]==='_source');
  keys(a.kibanaSavedObjectMeta,'searchSourceJSON');
  const raw=a.kibanaSavedObjectMeta.searchSourceJSON;
  requireShape(typeof raw==='string');
  const src=parse(Buffer.from(raw));
  keys(src,'indexRefName','query','filter');
  requireShape(Array.isArray(search.references) && search.references.length===1);
  const ref=search.references[0];
  keys(ref,'name','type','id');
  requireShape(ref.type==='index-pattern' && ref.id===pattern.id && ref.name===src.indexRefName &&
    ref.name==='kibanaSavedObjectMeta.searchSourceJSON.index');
  keys(src.query,'language','query');
  requireShape(['kuery','lucene'].includes(src.query.language) && src.query.query==='');
  if(empty(src.filter)) return {size:10,query:{match_all:{}}};
  requireShape(Array.isArray(src.filter) && src.filter.length<=8);
  const fields=new Set();
  const filters=[],excluded=[];
  for(const filter of src.filter){
    keys(filter,'query','meta');
    if(filter.meta!==undefined){
      keys(filter.meta,'disabled','negate');
      requireShape(filter.meta.disabled===false && typeof filter.meta.negate==='boolean');
    }
    keys(filter.query,'term');
    const term=filter.query.term;
    requireShape(term && typeof term==='object' && !Array.isArray(term) && Object.keys(term).length===1);
    const [field]=Object.keys(term);
    requireShape(/^[a-zA-Z][a-zA-Z0-9_]{0,63}$/.test(field) && !fields.has(field) &&
      typeof term[field]==='string' && term[field].length>0 && term[field].length<=256);
    fields.add(field);
    const destination=filter.meta?.negate ? excluded : filters;
    destination.push({term});
  }
  requireShape(filters.length>0);
  if(excluded.length) return {size:10,query:{bool:{filter:filters,must_not:excluded}}};
  return {size:10,query:filters.length===1 ? filters[0] : {bool:{filter:filters}}};
}

try {
  const index=process.argv[2];
  if(process.argv.length!==3 || !/^[a-z][a-z0-9_-]{0,63}$/.test(index)) throw new Error();
  const chunks=[];
  let size=0;
  for await(const chunk of process.stdin){
    size+=chunk.length;
    if(size>1048576) throw new Error();
    chunks.push(chunk);
  }
  const lines=new TextDecoder('utf-8',{fatal:true,ignoreBOM:true}).decode(Buffer.concat(chunks)).split(/\r?\n/);
  if(lines.at(-1)==='') lines.pop();
  requireShape(lines.length===2);
  const body=convert(lines.map(line=>parse(Buffer.from(line))),index);
  console.log(JSON.stringify(body));
} catch(error){
  process.exitCode=error===unsupported?2:1;
  console.error(error===unsupported?'Manual saved search review required':'Invalid saved search input or arguments');
}
