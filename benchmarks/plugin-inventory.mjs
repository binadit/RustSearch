// Schema evidence only. No plugin package is loaded.
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {join} from 'node:path';
import {pluginInventory} from '../tools/plugin-inventory.mjs';

const root=process.argv[2];
assert.equal(process.argv.length,3,'Expected SPEC_ROOT');
for(const [file,expected] of [
  ['namespaces/nodes.yaml','7c1833f37de92e546da2f9d9287a02f9d5f62a07cfaaecab2e78475a67a164fa'],
  ['schemas/nodes.info.yaml','c91a645d25808c692add2fdebacdb5d6ebf2405e96db6cf13a5fe14fc5932567'],
  ['schemas/_common.yaml','794891a982282c809a1d6b32f0025ebe84dfada58e1c076b34e2037359fdc20c']
]){
  const hash=createHash('sha256').update(readFileSync(join(root,'spec',file))).digest('hex');
  assert.equal(hash,expected,'Review the changed node/plugin schema');
}

const encode=value=>Buffer.from(JSON.stringify(value));
const base={name:'base',version:'1.0.0',opensearch_version:'3.9.0',java_version:'21',
  has_native_controller:false,extended_plugins:[]};
const custom={...base,name:'local-analysis',version:'3.9.0.1',has_native_controller:true,
  extended_plugins:['missing','base'],optional_extended_plugins:['optional']};
const scan=(version,plugins)=>pluginInventory(encode({version,plugins}));
const report=scan('3.9.0',[custom,base]);
assert.deepEqual(report,scan('3.9.0',[base,custom]));
assert.equal(report.version,'3.9.0');
assert.equal(report.reviewRequired,true);
assert.deepEqual(report.plugins[1],{
  ...custom,extended_plugins:['base','missing'],targetMatches:true,
  missingExtensions:['missing'],missingOptional:['optional'],optionalStatus:'reported'
});
assert.equal(report.plugins[0].optionalStatus,'unknown');
assert.equal(report.plugins[0].missingOptional,null);
assert.equal(scan('2.18.0',[base]).plugins[0].optionalStatus,'before-2.19');
assert.equal(scan('2.19.0',[custom]).plugins[0].targetMatches,false);
assert.equal(scan('2.9.0',[base]).plugins[0].optionalStatus,'before-2.19');
assert.deepEqual(scan('2.19.0',[{...base,optional_extended_plugins:[]}]).plugins[0].missingOptional,[]);
assert.equal(scan('1.0.0',[]).reviewRequired,true);
const many=Array.from({length:128},(_,i)=>({...base,name:'p'+i}));
assert.equal(scan('3.9.0',many).plugins.length,128);
const invalid=[
  {version:'3.9.0'}, {version:'2.18.0',plugins:[custom]}, {version:'3.10.0',plugins:[]},
  {version:'3.9',plugins:[]},{version:'3.9.0',plugins:[base,base]},
  {version:'3.9.0',plugins:[...many,base]}, {version:'3.9.0',plugins:[],settings:{plugins:{secret:'PRIVATE'}}},
  ...[{name:'bad name'},{settings:'PRIVATE'},{java_version:undefined},{version:null},
    {has_native_controller:0},{extended_plugins:['base']},{extended_plugins:['a','a']},
    {optional_extended_plugins:null},{opensearch_version:'3.x'}]
    .map(change=>({version:'3.9.0',plugins:[{...base,...change}]}))
].map(encode);
invalid.push(Buffer.from('{"version":"2.18.0","version":"3.9.0","plugins":[]}'),
  Buffer.from([255]),Buffer.alloc(1024*1024+1));
for(const bytes of invalid)assert.throws(()=>pluginInventory(bytes),{message:'Invalid plugin inventory projection'});
console.log('Pinned node/plugin schemas, 2.19 boundary, version drift, extensions, 128 plugins and',invalid.length,'refusals passed.');
