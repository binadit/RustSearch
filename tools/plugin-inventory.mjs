// One redacted node projection. Never read a plugin directory or load a package.
import {parseResponse} from './export-json.mjs';

function check(value){
  if(!value)throw new TypeError('Invalid plugin inventory projection');
}

function fields(record,names){
  check(record && typeof record==='object' && !Array.isArray(record) &&
    Object.keys(record).length===names.length && names.every(key=>Object.hasOwn(record,key)));
}

function name(value){
  return typeof value==='string' && /^[a-zA-Z0-9][a-zA-Z0-9._-]{0,127}$/.test(value);
}

function version(value){
  check(typeof value==='string' && /^[1-3]\.(0|[1-9]\d{0,2})\.(0|[1-9]\d{0,2})$/.test(value));
  return value.split('.').map(Number);
}

function extensions(list,owner){
  check(Array.isArray(list) && list.length<=32 && list.every(name) &&
    new Set(list).size===list.length && !list.includes(owner));
  return list.sort();
}

export function pluginInventory(bytes){
  check(bytes instanceof Uint8Array && bytes.byteLength<=1024*1024);
  let node;
  try{node=parseResponse(bytes,4,30000)}catch{check(false)}
  fields(node,['version','plugins']);
  const [major,minor,patch]=version(node.version);
  check(major<3 || minor<9 || (minor===9 && patch===0));
  const supportsOptional=major===3 || (major===2 && minor>=19);
  check(Array.isArray(node.plugins) && node.plugins.length<=128);
  const installed=new Set();
  for(const plugin of node.plugins){
    check(name(plugin?.name) && !installed.has(plugin.name));
    installed.add(plugin.name);
  }
  const missing=id=>!installed.has(id);
  const plugins=node.plugins.map(plugin=>{
    const reported=Object.hasOwn(plugin,'optional_extended_plugins');
    const keys=['name','version','opensearch_version','java_version','has_native_controller','extended_plugins'];
    if(reported)keys.push('optional_extended_plugins');
    fields(plugin,keys);
    check(name(plugin.version) && name(plugin.java_version) && typeof plugin.has_native_controller==='boolean');
    version(plugin.opensearch_version);
    const required=extensions(plugin.extended_plugins,plugin.name);
    check(!reported || supportsOptional);
    const optional=reported?extensions(plugin.optional_extended_plugins,plugin.name):null;
    return {
      ...plugin,targetMatches:plugin.opensearch_version===node.version,
      missingExtensions:required.filter(missing),missingOptional:optional?.filter(missing)??null,
      optionalStatus:reported?'reported':supportsOptional?'unknown':'before-2.19'
    };
  });
  plugins.sort((a,b)=>a.name<b.name?-1:a.name>b.name?1:0);
  return {version:node.version,reviewRequired:true,plugins};
}
