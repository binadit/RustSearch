// Offline metadata inventory. Only fixed labels, ordinals and counts leave this process.
import {realpathSync,closeSync,constants,fstatSync,lstatSync,openSync,readSync} from 'node:fs';

function requireValid(value) {
  if (!value) throw new Error();
}
function object(v) {
  requireValid(v && typeof v==='object' && !Array.isArray(v));
  return v;
}
function list(v) {
  requireValid(Array.isArray(v) && v.length<=1024);
  return v;
}
function text(v) {
  requireValid(typeof v==='string' && v.trim().length);
}
function input(path) {
  requireValid(constants.O_NOFOLLOW && constants.O_NONBLOCK);
  const prior=lstatSync(path,{bigint:true});
  requireValid(prior.isFile());
  const fd=openSync(path,constants.O_RDONLY|constants.O_NOFOLLOW|constants.O_NONBLOCK);
  try {
    const stat=fstatSync(fd,{bigint:true});
    requireValid(stat.dev===prior.dev && stat.ino===prior.ino);
    requireValid(stat.isFile() && stat.size>0n && stat.size<=1048576n);
    const bytes=Buffer.alloc(Number(stat.size)+1);
    let at=0;
    while (at<bytes.length) {
      const n=readSync(fd,bytes,at,bytes.length-at);
      if (!n) break;
      at+=n;
    }
    const after=fstatSync(fd,{bigint:true});
    requireValid(at===bytes.length-1 && stat.mtimeNs===after.mtimeNs && stat.ctimeNs===after.ctimeNs);
    return new TextDecoder('utf-8',{fatal:true}).decode(bytes.subarray(0,at));
  } finally { closeSync(fd); }
}

// JSON.parse validates syntax but collapses duplicate keys. Check original
// strings (including escaped names) before assessing the resulting object.
function parse(raw) {
  const data=object(JSON.parse(raw));
  const stack=[];
  let members=0;
  for (let i=0;i<raw.length;i++) {
    const c=raw[i];
    if (c==='{' || c==='[') {
      requireValid(stack.length<48);
      stack.push(c==='{'?new Set():null);
    } else if (c==='}' || c===']') stack.pop();
    else if (c==='"') {
      const start=i;
      while (raw[++i]!=='"') if (raw[i]==='\\') i++;
      let next=i+1;
      while (next<raw.length && /\s/.test(raw[next])) next++;
      if (raw[next]===':') {
        const name=JSON.parse(raw.slice(start,i+1));
        const keys=stack.at(-1);
        requireValid(++members<=32768 && !keys.has(name));
        keys.add(name);
      }
    }
  }
  return data;
}

function extra(obj,known) {
  return Object.keys(obj).filter(k=>!known.includes(k)).length;
}
function count(group,code,n=1) {
  if (n) group[code]=(group[code]??0)+n;
}

function settings(value,review) {
  if (value===undefined) return null;
  const result={analysis:0,topology:0,generated:0,other:0};
  // Count one analysis block per named settings key, without inspecting
  // analyzer definitions or printing free-form configuration values.
  function inspect(options,inside) {
    for (const [key,v] of Object.entries(object(options))) {
      if (!inside && key==='index') { inspect(v,true); continue; }
      const name=inside?key:key.replace(/^index\./,'');
      if (/^analysis(\.|$)/.test(name)) {
        if (name==='analysis') object(v);
        result.analysis++;
      } else if (['number_of_shards','number_of_replicas','number_of_routing_shards'].includes(name)) result.topology++;
      else if (['uuid','provided_name','creation_date','version','version.created'].includes(name)) result.generated++;
      else {
        // Preserve the v1 total. Only emit fixed review labels, never free-form
        // plugin names, block values, pipeline identifiers or credentials.
        result.other++;
        if (/^(plugins|opendistro)(\.|$)/.test(name)) count(review,'plugin_settings');
        else if (/^knn(\.|$)/.test(name)) count(review,'vector_settings');
        else if (/^blocks(\.|$)/.test(name)) count(review,'access_blocks');
        else if (name==='default_pipeline' || name==='final_pipeline') count(review,'ingest_pipeline');
        else if (name==='search.default_pipeline' ||
          (name==='search' && v && typeof v==='object' && Object.hasOwn(v,'default_pipeline'))) {
          count(review,'search_pipeline');
        }
      }
    }
  }
  inspect(value,false);
  return result;
}

const kinds=['text','keyword','boolean','long','double','date','nested','object','knn_vector'];
const profiles=['rs_fold_v1','rs_nl_stem_v1','rs_en_stem_v1'];
function inventory(item,position) {
  object(item);
  const unsupported={}, review={}, types={}, analyzers={};
  const row={position,fields:null,types,analyzers,settings:settings(item.settings,review),unsupported,review};
  count(review,'other_metadata',extra(item,['mappings','aliases','settings']));
  if (item.aliases!==undefined) count(review,'aliases',Object.keys(object(item.aliases)).length);
  if (item.mappings===undefined) return row;
  const map=object(item.mappings);
  count(unsupported,'mapping_option',extra(map,['properties']));
  if (map.properties===undefined) { count(unsupported,'empty_mapping'); return row; }
  row.fields=0;
  let children=0;
  const paths=new Map();
  const objectPaths=new Set();
  function add(path,kind) {
    row.fields++;
    if (paths.has(path)) count(unsupported,'path_collision');
    else paths.set(path,kind);
  }
  function visit(properties,prefix='',nested=false) {
    const entries=Object.entries(object(properties));
    if (!entries.length) count(unsupported,'empty_mapping');
    if (entries.length>256) count(unsupported,'property_limit');
    for (const [name,spec] of entries) {
      object(spec);
      const kind=spec.type===undefined && spec.properties!==undefined?'object':spec.type;
      const path=prefix+name;
      const valid=Buffer.byteLength(path)<=128 && path.split('.').length<=16 &&
        name.split('.').every(s=>!s.startsWith('_') && /^[-@\p{L}\p{N}_]+$/u.test(s));
      if (!valid) count(unsupported,'field_name');
      if (nested) {
        children++;
        if (name.includes('.') || !['keyword','long','boolean'].includes(kind)) count(unsupported,'nested_child');
      }
      if (!kinds.includes(kind)) {
        count(unsupported,'field_type');
        count(types,'other');
        if (valid) add(path,'other');
        else row.fields++;
        continue;
      }
      // Never use an unchecked input string as a report key.
      count(types,kind);
      if (kind!=='object') {
        if (valid) add(path,kind);
        else row.fields++;
      }
      if (kind==='object' || kind==='nested') {
        if (kind==='object' && valid) objectPaths.add(path);
        count(unsupported,'field_option',extra(spec,['type','properties']));
        if (kind==='nested') {
          count(review,'nested_semantics');
          if (prefix || name.includes('.')) count(unsupported,'nested_path');
        }
        if (spec.properties===undefined) count(unsupported,'empty_mapping');
        else visit(spec.properties,valid?path+'.':'_',kind==='nested');
        continue;
      }
      if (kind==='knn_vector') {
        count(unsupported,'field_option',extra(spec,['type','dimension']));
        count(review,'vector_semantics');
        if (path.includes('.') || !Number.isInteger(spec.dimension) || spec.dimension<1 ||
            spec.dimension>2048 || types.knn_vector>4) count(unsupported,'vector');
        continue;
      }
      count(unsupported,'field_option',extra(spec,['type','fields','analyzer']));
      if (kind==='text') count(review,'text_analysis');
      if (kind==='date') count(review,'date_semantics');
      if (spec.analyzer!==undefined) {
        if (kind==='text' && profiles.includes(spec.analyzer)) count(analyzers,'rustsearch');
        else { count(analyzers,'other'); count(unsupported,'analyzer'); }
      } else if (kind==='text') count(analyzers,'default');
      if (spec.fields!==undefined) {
        if (kind==='text' && JSON.stringify(spec.fields)==='{"keyword":{"type":"keyword"}}') {
          count(types,'keyword');
          if (valid && Buffer.byteLength(path)<=120 && path.split('.').length<16) add(path+'.keyword','keyword');
          else { row.fields++; count(unsupported,'field_name'); }
        } else count(unsupported,'multi_field');
      }
    }
  }
  visit(map.properties);
  if (row.fields>256) count(unsupported,'field_limit');
  if (children>16) count(unsupported,'nested_limit');
  for (const path of objectPaths) if (paths.has(path)) count(unsupported,'path_collision');
  for (const [path,kind] of paths) {
    for (let i=path.indexOf('.');i>=0;i=path.indexOf('.',i+1)) {
      const parent=paths.get(path.slice(0,i));
      if (!parent || (parent==='text' && path.slice(i)==='.keyword' && kind==='keyword')) continue;
      if (parent==='nested' && !path.slice(i+1).includes('.') && Object.hasOwn(map.properties[path.slice(0,i)]?.properties??{},path.slice(i+1))) continue;
      count(unsupported,'path_collision');
    }
  }
  return row;
}

function assess(data) {
  const indices=Object.values(object(data.indices));
  requireValid(indices.length>=1 && indices.length<=128);
  const report={format:'rustsearch-assessment-v1',extra_sections:extra(data,['indices','scripts','plugins']),
    scripts:null,plugins:null,indices:indices.map((item,i)=>inventory(item,i+1))};
  if (data.scripts!==undefined) {
    const scripts=list(data.scripts);
    report.scripts={count:scripts.length,painless:0,other:0};
    for (const entry of scripts) {
      const script=Object.hasOwn(object(entry),'script')?object(entry.script):entry;
      text(script.lang);
      text(script.source);
      count(report.scripts,script.lang==='painless'?'painless':'other');
    }
  }
  if (data.plugins!==undefined) {
    const plugins=list(data.plugins);
    for (const plugin of plugins) text(object(plugin).name);
    report.plugins={count:plugins.length};
  }
  return report;
}

export function assessInventory(raw) {
  requireValid(typeof raw==='string' && Buffer.byteLength(raw)<=1048576);
  return assess(parse(raw));
}

// Node 22.13 predates import.meta.main.
if (import.meta.main ?? (process.argv[1] && realpathSync(process.argv[1])===import.meta.filename)) {
  try {
    requireValid(process.argv.length===3);
    const out=JSON.stringify(assessInventory(input(process.argv[2])))+'\n';
    requireValid(Buffer.byteLength(out)<=256*1024);
    process.stdout.write(out);
  } catch {
    process.stderr.write('Invalid or oversized local migration inventory\n');
    process.exitCode=1;
  }
}
