// Local, synthetic migration inventories only. No running service required.
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {mkdtempSync,readFileSync,readdirSync,rmSync,symlinkSync,writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';

const secret='PRIVATE_CANARY_42';
const dir=mkdtempSync(join(tmpdir(),'assess-'));
const file=join(dir,secret);
const tool=fileURLToPath(new URL('../tools/assess.mjs',import.meta.url));
function call(path,success) {
  const {status,stdout,stderr}=spawnSync(process.execPath,[tool,path],{encoding:'utf8',timeout:5000});
  assert.ok(!stdout.includes(secret) && !stderr.includes(secret));
  assert.equal(status,success?0:1);
  if (!success) {
    assert.equal(stdout,'');
    assert.equal(stderr,'Invalid or oversized local migration inventory\n');
    return;
  }
  assert.equal(stderr,'');
  assert.ok(Buffer.byteLength(stdout)<=256*1024);
  return JSON.parse(stdout);
}
function report(input) {
  const text=JSON.stringify(input);
  writeFileSync(file,text);
  const out=call(file,true);
  assert.deepEqual(call(file,true),out);
  assert.equal(readFileSync(file,'utf8'),text);
  assert.deepEqual(readdirSync(dir),[secret]);
  return out;
}
try {
  const fields={title:{type:'text',analyzer:'rs_fold_v1',fields:{keyword:{type:'keyword'}}},
    group:{properties:{created:{type:'date'},active:{type:'boolean'}}},qty:{type:'long'}};
  const clean=report({indices:{[secret]:{mappings:{properties:fields},settings:{}}},scripts:[],plugins:[]});
  assert.equal(clean.format,'rustsearch-assessment-v1');
  assert.equal(clean.indices[0].fields,5);
  assert.equal(clean.indices[0].types.keyword,1);
  assert.deepEqual(clean.indices[0].unsupported,{});
  assert.equal(clean.indices[0].analyzers.rustsearch,1);
  assert.equal(clean.indices[0].review.text_analysis,1);
  assert.equal(clean.scripts.count,0);
  assert.equal(clean.plugins.count,0);
  const unknown=report({indices:{sample:{}}});
  assert.equal(unknown.scripts,null);
  assert.equal(unknown.plugins,null);
  assert.equal(unknown.indices[0].fields,null);
  assert.equal(unknown.indices[0].settings,null);
  const incompatible=report({indices:{[secret]:{
    mappings:{dynamic:false,properties:{[secret]:{type:secret},name:{type:'text',analyzer:secret,search_analyzer:secret},
      title:{type:'text',fields:{keyword:{type:'keyword',ignore_above:256}}},
      tags:{type:'nested',properties:{child:{type:'text'}}},
      vector:{type:'knn_vector',dimension:4096},foo:{type:'keyword'},'foo.more':{type:'long'}}},
    aliases:{[secret]:{}},settings:{index:{analysis:{analyzer:{[secret]:{type:'custom',tokenizer:secret}}},number_of_shards:'3'},[secret]:secret}
  }},scripts:[{lang:'painless',source:secret},{script:{lang:secret,source:secret}}],plugins:[{name:secret}], [secret]:true});
  const row=incompatible.indices[0];
  assert.equal(row.position,1);
  assert.equal(row.unsupported.field_type,1);
  assert.equal(row.unsupported.mapping_option,1);
  assert.equal(row.unsupported.field_option,1);
  assert.equal(row.unsupported.multi_field,1);
  assert.equal(row.unsupported.nested_child,1);
  assert.equal(row.unsupported.vector,1);
  assert.equal(row.unsupported.path_collision,1);
  assert.equal(row.unsupported.analyzer,1);
  assert.equal(row.settings.analysis,1);
  assert.equal(row.settings.topology,1);
  assert.equal(row.settings.other,1);
  assert.equal(row.review.aliases,1);
  assert.equal(incompatible.extra_sections,1);
  assert.deepEqual(incompatible.scripts,{count:2,painless:1,other:1});
  assert.deepEqual(incompatible.plugins,{count:1});
  const settingsReview=report({indices:{
    nested:{settings:{index:{plugins:{[secret]:secret},default_pipeline:secret,final_pipeline:secret,
      knn:'false',search:{default_pipeline:secret},blocks:{read_only:'false'},other:secret}}},
    flat:{settings:{['index.plugins.'+secret]:secret,'index.knn.algo_param.ef_search':secret,
      'index.search.default_pipeline':secret,'index.blocks.write':secret,'index.default_pipeline':secret,
      'index.final_pipeline':secret,plugins_extra:secret}},
    unknown:{settings:{index:{search:{other:secret},default_pipeline_extra:secret,knn2:secret}}},
    absent:{}
  }});
  for(const entry of settingsReview.indices.slice(0,2)){
    assert.equal(entry.settings.other,7);
    assert.deepEqual(entry.review,{plugin_settings:1,ingest_pipeline:2,search_pipeline:1,
      vector_settings:1,access_blocks:1});
  }
  assert.deepEqual(settingsReview.indices[2].review,{});
  assert.equal(settingsReview.indices[3].settings,null);
  const large=report({indices:{x:{mappings:{properties:Object.fromEntries(Array.from({length:257},(_,i)=>['f'+i,{type:'long'}]))}}}});
  assert.equal(large.indices[0].unsupported.field_limit,1);
  const limits=report({indices:{x:{mappings:{properties:{
    ['é'.repeat(65)]:{type:'text'},
    invalid:{type:'nested',properties:Object.fromEntries(Array.from({length:17},(_,i)=>['x'+i,{type:'long'}]))},
    'invalid.outside':{type:'long'},
    valid:{type:'nested',properties:{child:{type:'keyword'}}},
    __ignored:{type:'boolean'},constructor:{type:'long'},
    [secret]:{type:'text',analyzer:'constructor'},
    'a.b':{type:'long'},a:{properties:{b:{type:'long'}}}
  }},settings:{'index.analysis.tokenizer.token.type':'private','index.uuid':secret}}}});
  assert.equal(limits.indices[0].unsupported.field_name,2);
  assert.equal(limits.indices[0].unsupported.nested_limit,1);
  assert.equal(limits.indices[0].unsupported.path_collision,2);
  assert.equal(limits.indices[0].settings.analysis,1);
  assert.equal(limits.indices[0].settings.generated,1);
  const max=report({indices:Object.fromEntries(Array.from({length:128},(_,i)=>['idx'+i,{}]))});
  assert.equal(max.indices[127].position,128);
  for (const bad of [
    JSON.stringify({indices:Object.fromEntries(Array.from({length:129},(_,i)=>['idx'+i,{}]))}),
    JSON.stringify({indices:{x:{}},plugins:Array(1025).fill({name:secret})}),
    JSON.stringify({indices:{x:{}},scripts:Array(1025).fill({lang:'painless',source:secret})}),
    JSON.stringify({indices:{x:{}},other:Array(32768).fill({k:0})}),
    secret,'{}','{"indices":{"x":{},"\\u0078":{}}}',
    '{"indices":{"x":{}},"scripts":[{}]}','{"indices":{"x":{"settings":null}}}',
    '{"indices":{"x":{}},"plugins":[{"name":false}]}',
    '{"indices":{"x":{}},"deep":'+'['.repeat(50)+'0'+']'.repeat(50)+'}',
    Buffer.from([255]),' '.repeat(1024*1024+1)]) {
    writeFileSync(file,bad);
    call(file,false);
  }
  writeFileSync(file,'{"indices":{"x":{}}}');
  symlinkSync(file,join(dir,'link'));
  call(join(dir,'link'),false);
  call(dir,false);
  call(join(dir,'missing'),false);
  console.log('Offline migration inventory, boundaries and redaction passed');
} finally { rmSync(dir,{recursive:true,force:true}); }
